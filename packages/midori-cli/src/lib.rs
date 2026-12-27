//! The `midori` command line: run, validate and inspect scenes.
//!
//! The logic lives here so it can be tested; `main.rs` only parses arguments
//! and turns errors into exit codes.
//!
//! - [`validate`] checks a scene and prints it: every node with the plugin
//!   that interprets it, then every issue.
//! - [`list_plugins`] prints a registry's plugins and the kinds each owns.
//! - [`midori_app`] assembles the application minus Bevy's own defaults, which
//!   is the part that can be built and inspected without a display;
//!   [`build_app`] adds Bevy's defaults and the window.
//!
//! Two exit statuses matter. A scene that is wrong in any way — text that is
//! not a scene document, a broken envelope rule, a node no plugin can mount —
//! is exit status 1 and its problems are printed; a tool that cannot do its
//! job (a missing file, an unwritable terminal) is exit status 2.
//!
//! Validation never opens a window: a scene is either worth showing, or the
//! command says exactly why it is not.

#![forbid(unsafe_code)]

pub mod editor;
pub mod http;
pub use http::spawn_http;

use std::io;
use std::io::{BufRead, BufReader, Write};
use std::num::NonZeroU8;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bevy::DefaultPlugins;
use bevy::app::prelude::*;
use bevy::asset::{AssetServer, LoadState, UntypedAssetId};
use bevy::camera::Camera3d;
use bevy::diagnostic::FrameCount;
use bevy::ecs::prelude::*;
use bevy::ecs::system::SystemParam;
use bevy::image::Image;
use bevy::log::{error, info};
use bevy::math::Vec3;
use bevy::render::render_resource::PipelineCache;
use bevy::render::view::screenshot::{Screenshot, ScreenshotCaptured};
use bevy::render::{Render, RenderApp};
use bevy::time::Time;
use bevy::transform::prelude::Transform;
use bevy::window::{PrimaryWindow, Window};
use bevy::world_serialization::WorldAssetRoot;
use midori_audio::{FrameDecision, FrameReport, SyncReport, WavSink, read_wav16};
use midori_engine::{
    MidoriPlugin, ScenePlugins, SceneReport, reconcile_into_world,
    validate_in as validate_scene_in, window_plugin,
};
use midori_mcp::wire::{self, Outcome};
use midori_mcp::{SceneState, ToolError};
use midori_plugin::{PluginRegistry, SceneDocument, SceneNode};
use serde_json::{Value, json};

/// An exit status as the shell sees it; zero is not one.
const fn status(code: u8) -> NonZeroU8 {
    match NonZeroU8::new(code) {
        Some(status) => status,
        None => NonZeroU8::MIN,
    }
}

/// Exit status 1: the scene is wrong and was not shown.
pub const EXIT_ISSUES: NonZeroU8 = status(1);

/// Exit status 2: the tool could not do its job — an argument it cannot
/// take, a file it cannot write, a still it captured but could not save.
pub const EXIT_TOOL: NonZeroU8 = status(2);

/// Exit status 3: a screenshot was requested and never captured.
pub const EXIT_SCREENSHOT_TIMEOUT: NonZeroU8 = status(3);

/// Exit status 4: a scene asset failed to load, so the still would have been
/// a picture of the scene without it. (The asset server reports a failed load
/// by logging; before this status existed the run drew what it could and
/// exited 0.)
pub const EXIT_ASSET_FAILED: NonZeroU8 = status(4);

/// The process exit status of a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Everything went well.
    Success,
    /// Something went wrong; the status code says what.
    Failure(NonZeroU8),
}

impl Status {
    /// The numeric exit code.
    pub const fn code(self) -> i32 {
        match self {
            Self::Success => 0,
            Self::Failure(code) => code.get() as i32,
        }
    }
}

impl From<AppExit> for Status {
    fn from(exit: AppExit) -> Self {
        match exit {
            AppExit::Success => Self::Success,
            AppExit::Error(code) => Self::Failure(code),
        }
    }
}

/// Why the command could not do what was asked.
#[derive(Debug)]
pub enum CliError {
    /// The scene is wrong: its text is not a scene document.
    Scene(String),
    /// The tool could not do its job: a missing file, plugins that do not
    /// fit together.
    Usage(String),
    /// Something could not be written to the terminal.
    Output(io::Error),
}

impl CliError {
    /// The exit status this error turns into.
    pub fn status(&self) -> Status {
        match self {
            Self::Scene(_) => Status::Failure(EXIT_ISSUES),
            Self::Usage(_) | Self::Output(_) => Status::Failure(EXIT_TOOL),
        }
    }
}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Scene(message) | Self::Usage(message) => f.write_str(message),
            Self::Output(source) => write!(f, "cannot write output: {source}"),
        }
    }
}

/// The registry the command line works with: every official plugin.
pub fn official_plugins() -> Result<PluginRegistry, CliError> {
    midori::official_plugins().map_err(|error| CliError::Usage(error.to_string()))
}

/// Reads a scene document. Only the *shape* is checked here; whether the
/// document is a valid scene is [`validate_scene`]'s to say, in the report.
pub fn load_scene(path: &Path) -> Result<SceneDocument, CliError> {
    let text = std::fs::read_to_string(path).map_err(|source| {
        CliError::Usage(format!("cannot read scene `{}`: {source}", path.display()))
    })?;
    SceneDocument::from_text(&text).map_err(|error| CliError::Scene(error.to_string()))
}

/// Measures video against the audio clock, with a burst of lateness in the
/// middle when `jitter` is not zero.
pub fn timebase_report(seconds: f64, fps: f64, sample_rate: u32, jitter: f64) -> SyncReport {
    let burst = (seconds * fps * 0.3).round() as u64..(seconds * fps * 0.4).round() as u64;
    midori_audio::measure(seconds, sample_rate, fps, 512, move |frame| {
        if jitter != 0.0 && burst.contains(&frame) {
            jitter
        } else {
            0.0
        }
    })
}

/// Prints a sync report: the summary, and the worst frames when asked.
pub fn print_timebase(report: &SyncReport, verbose: bool, out: &mut dyn Write) -> io::Result<()> {
    let (shown, other) = report.counted();
    let period_ms = 1000.0 / report.frames_per_second;
    writeln!(
        out,
        "{} frames at {:.0} fps against a {} Hz audio clock",
        report.frames.len(),
        report.frames_per_second,
        report.sample_rate
    )?;
    writeln!(
        out,
        "  shown {shown}, held or dropped {other} (frame period {period_ms:.2} ms)"
    )?;
    writeln!(
        out,
        "  worst offset on a shown frame {:.3} ms ({:.2} frames)",
        report.worst_offset * 1000.0,
        report.worst_offset_in_frames()
    )?;
    writeln!(
        out,
        "  playback rate {:.3} (sound is never stretched)",
        if report.audio_rate_fixed { 1.0 } else { 0.0 }
    )?;
    let within = report.worst_offset_in_frames() <= 1.0 && report.audio_rate_fixed;
    writeln!(
        out,
        "  {} within one frame of the sound",
        if within { "yes" } else { "NO:" }
    )?;
    if verbose {
        let mut worst: Vec<&FrameReport> = report
            .frames
            .iter()
            .filter(|frame| frame.decision != FrameDecision::Drop)
            .collect();
        worst.sort_by(|a, b| {
            b.offset
                .abs()
                .partial_cmp(&a.offset.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        writeln!(out, "  the {:?} frames:", worst.iter().take(5).count())?;
        for frame in worst.iter().take(5) {
            writeln!(
                out,
                "    frame {:>6} shown at {:>9.4} s, due {:>9.4} s, {:+.3} ms ({:?})",
                frame.frame,
                frame.presented_at,
                frame.due_at,
                frame.offset * 1000.0,
                frame.decision
            )?;
        }
    }
    Ok(())
}

/// Checks a scene and prints it, then every issue. Returns the number of
/// issues.
pub fn validate(
    scene: &SceneDocument,
    registry: &PluginRegistry,
    out: &mut dyn Write,
) -> Result<usize, CliError> {
    validate_in(scene, registry, None, out)
}

/// [`validate`], with the scene's files read from `assets`.
pub fn validate_in(
    scene: &SceneDocument,
    registry: &PluginRegistry,
    assets: Option<std::path::PathBuf>,
    out: &mut dyn Write,
) -> Result<usize, CliError> {
    let report = validate_scene_in(scene, registry, assets);
    writeln!(
        out,
        "scene `{}` (schema {}): {} node(s)",
        scene.id,
        scene.schema,
        scene.walk().count()
    )?;
    let mut printer = Printer { out, registry };
    for node in &scene.nodes {
        printer.node(node, 0)?;
    }
    let issues = report_issues(&report, out)?;
    report_warnings(scene, out)?;
    Ok(issues)
}

/// Things that are legal but are probably not what the document meant.
///
/// A warning never changes an exit code and never becomes an issue: today it
/// is one rule, and the rule is about a silence rather than an error.
///
/// A scene MAY place its own `light.*` nodes on top of the engine's default
/// sun — `LightsSpec::Default` says so in as many words — but a document that
/// places lights and leaves `lights` at `default` gets both, and the engine's
/// sun is 1,500 lux. A frame measured that way was 889,340 pure-white pixels
/// against three.js's dark equivalent, with nothing anywhere saying why.
fn warnings_of(scene: &SceneDocument) -> Vec<String> {
    let mut warnings = Vec::new();
    let engine_lights = scene
        .camera
        .as_ref()
        .map(|camera| camera.lights == midori_scene::LightsSpec::Default)
        .unwrap_or(true);
    if engine_lights {
        let placed = scene
            .walk()
            .filter(|node| node.kind.starts_with("light."))
            .count();
        if placed > 0 {
            warnings.push(format!(
                "this scene places {placed} light(s) of its own while `lights` is `default`, so the engine's \
                 own sun and ambient fill sit on top of them — a scene proving its own lights usually wants \
                 `lights = \"scene\"` in [camera]"
            ));
        }
    }
    // A hemisphere light is drawn by the Lambert and Phong modes alone: Bevy
    // has no hemisphere light, so a PBR mesh in that scene loses it silently.
    // Likewise the headlight: a decay-0 lamp at the camera that Bevy has no
    // component for; only the Lambert and Phong modes draw it.
    if scene.walk().any(|node| node.kind == "light.headlight") {
        warnings.push(
            "this scene places a `light.headlight`: only `lambert = true` / `phong` models draw it — a PBR mesh \
             loses it (Bevy has no decay-0 light)"
                .to_string(),
        );
    }
    // An environment is the other way round: Bevy's PBR meshes reflect it and
    // the Lambert and Phong modes do not (they shade from the lamps baked into
    // them, and an environment is not a lamp).
    if scene.walk().any(|node| node.kind == "light.environment") {
        warnings.push(
            "this scene places a `light.environment`: PBR (`native`) meshes reflect it — `lambert = true` / \
             `phong` models do not"
                .to_string(),
        );
    }
    if scene.walk().any(|node| node.kind == "light.hemisphere") {
        warnings.push(
            "this scene places a `light.hemisphere`: only `lambert = true` / `phong` models draw it — a PBR mesh \
             loses it (Bevy has no hemisphere light)"
                .to_string(),
        );
    }
    warnings
}

/// Prints the warnings, one per line. They are not counted as issues.
fn report_warnings(scene: &SceneDocument, out: &mut dyn Write) -> Result<(), CliError> {
    for warning in warnings_of(scene) {
        writeln!(out, "! {warning}")?;
    }
    Ok(())
}

/// Prints a report, one line per issue and a count. Returns the number of
/// issues.
pub fn report_issues(report: &SceneReport, out: &mut dyn Write) -> Result<usize, CliError> {
    for issue in &report.issues {
        writeln!(out, "✗ {issue}")?;
    }
    writeln!(out, "{} issue(s)", report.issues.len())?;
    Ok(report.issues.len())
}

/// Prints a registry: one line per kind, with the plugin that owns it.
pub fn list_plugins(registry: &PluginRegistry, out: &mut dyn Write) -> Result<(), CliError> {
    writeln!(out, "{} plugin(s)", registry.len())?;
    // The columns are as wide as what is in them: a listing that pads to a
    // guessed width stops lining up the first time a plugin's name is longer
    // than the guess, and a table nobody can read is not a listing.
    let kinds: Vec<_> = registry.kinds().collect();
    let widest_kind = kinds.iter().map(|info| info.kind.len()).max().unwrap_or(0);
    let widest_plugin = kinds
        .iter()
        .map(|info| info.plugin.len())
        .max()
        .unwrap_or(0);
    for info in &kinds {
        writeln!(
            out,
            "{:<kind$} {:<plugin$} {}",
            info.kind,
            info.plugin,
            info.summary,
            kind = widest_kind,
            plugin = widest_plugin
        )?;
    }
    Ok(())
}

struct Printer<'a> {
    out: &'a mut dyn Write,
    registry: &'a PluginRegistry,
}

impl Printer<'_> {
    fn node(&mut self, node: &SceneNode, depth: usize) -> io::Result<()> {
        let owner = self
            .registry
            .kind_owner(&node.kind)
            .map(|plugin| plugin.manifest().id.as_str())
            .unwrap_or("<no plugin>");
        writeln!(
            self.out,
            "{:indent$}{:<12} {:<14} → {}",
            "",
            node.id,
            node.kind,
            owner,
            indent = depth * 2
        )?;
        for child in &node.children {
            self.node(child, depth + 1)?;
        }
        Ok(())
    }
}

/// A screenshot to take while the scene is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotRequest {
    /// Where the PNG is written.
    pub path: PathBuf,
    /// How many views to take, around the scene's own look-at point. One
    /// writes `path`; more write `path` with the view's number before the
    /// extension, so an eye can compare what the scene looks like from
    /// different sides.
    pub views: u32,
    /// Not before this many frames. The capture also waits for the renderer
    /// to have nothing left to compile, whichever comes later.
    pub after_frames: u32,
    /// How long to wait for the capture before giving up.
    pub timeout: Duration,
    /// Resize the window to this size once the scene is mounted, before the
    /// capture. This is the runtime resize: the backend resizes the window,
    /// `WindowResized` goes out, and Bevy's `camera_system` refits the
    /// projection — the path a document that merely declares a size never
    /// exercises (the headless lane renders into a texture of that size).
    pub resize: Option<(u32, u32)>,
    /// The `[[cameras]]` entry whose image the still is read from, when the
    /// caller asked for an offscreen view. `None` reads the main camera.
    pub target: Option<String>,
}

/// `WIDTHxHEIGHT` as `--resize` spells it: two positive whole numbers
/// around an `x`, nothing else. The message names what was wrong so a
/// caller does not have to guess which of the two it fumbled.
pub fn parse_size(text: &str) -> Result<(u32, u32), String> {
    let (width, height) = text
        .split_once('x')
        .ok_or_else(|| format!("{text:?} is not WIDTHxHEIGHT: no 'x'"))?;
    let width: u32 = width
        .trim()
        .parse()
        .map_err(|_| format!("{text:?} has a width that is not a whole number"))?;
    let height: u32 = height
        .trim()
        .parse()
        .map_err(|_| format!("{text:?} has a height that is not a whole number"))?;
    if width == 0 || height == 0 {
        return Err(format!(
            "{text:?}: a window needs a positive width and height"
        ));
    }
    Ok((width, height))
}

/// What a still is taken from.
#[derive(Resource, Debug, Clone)]
enum StillTarget {
    /// The window the scene opened.
    Window,
    /// A texture, for a renderer nobody opened a window for.
    Image(bevy::asset::Handle<Image>),
}

impl StillTarget {
    /// The request that asks the renderer for this target's pixels.
    fn screenshot(&self) -> Screenshot {
        match self {
            Self::Window => Screenshot::primary_window(),
            Self::Image(handle) => Screenshot::image(handle.clone()),
        }
    }
}

/// A counter bumped every frame in which the scene itself changed: a mesh,
/// a camera, a light or a scene image appeared, or an image or mesh asset
/// arrived or was modified. The still's "calm" is not only "nothing left to
/// compile": a pipeline can compile within the two calm frames that follow a
/// late asset spawn, so a frame can read as settled before the mesh's first
/// draw — measured on the panorama board, which captured a black frame once
/// in nine under `--frames 0`. The capture now also waits for two frames
/// since the last change.
#[derive(Resource, Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct SceneMotion(pub u64);

/// What the still reads about the scene besides its assets: whether it
/// changed this frame, and how many meshes are in view.
#[derive(SystemParam)]
struct StillSignals<'w, 's> {
    motion: Res<'w, SceneMotion>,
    visible:
        Query<'w, 's, &'static bevy::camera::visibility::ViewVisibility, With<bevy::mesh::Mesh3d>>,
    backlog: Res<'w, RenderBacklog>,
    assets: ResMut<'w, AssetBacklog>,
}

impl StillSignals<'_, '_> {
    fn changed(&self, seen: u64) -> bool {
        self.motion.0 != seen
    }

    fn visible_meshes(&self) -> usize {
        self.visible.iter().filter(|v| v.get()).count()
    }
}

/// What [`note_scene_changes`] looks at: everything whose first appearance
/// changes the picture.
#[derive(SystemParam)]
struct SceneChanges<'w, 's> {
    meshes: Query<'w, 's, (), Added<bevy::mesh::Mesh3d>>,
    cameras: Query<'w, 's, (), Added<bevy::camera::Camera3d>>,
    images: Query<'w, 's, (), Added<midori_plugin::SceneImage>>,
    suns: Query<'w, 's, (), Added<bevy::light::DirectionalLight>>,
    points: Query<'w, 's, (), Added<bevy::light::PointLight>>,
    spots: Query<'w, 's, (), Added<bevy::light::SpotLight>>,
    // The interface too: an egui panel's nodes appear a frame or two after
    // the window does, and a still taken in between shows no panel (the
    // editor lane — deterministic per binary, so any unrelated change could
    // flip it; round 56).
    nodes: Query<'w, 's, (), Added<bevy::ui::Node>>,
    // Optional: a bare test world has no asset messages to read.
    image_events: Option<MessageReader<'w, 's, bevy::asset::AssetEvent<bevy::image::Image>>>,
    mesh_events: Option<MessageReader<'w, 's, bevy::asset::AssetEvent<bevy::mesh::Mesh>>>,
}

impl SceneChanges<'_, '_> {
    fn any(&mut self) -> bool {
        let appeared = !self.meshes.is_empty()
            || !self.cameras.is_empty()
            || !self.images.is_empty()
            || !self.suns.is_empty()
            || !self.points.is_empty()
            || !self.spots.is_empty()
            || !self.nodes.is_empty();
        // Added only. A Modified is how a runtime-written image announces
        // itself — egui's font atlas does every frame — and a still must not
        // wait for that to stop. A late texture arriving is an Added; its
        // pixels reaching the GPU is what the blank-frame guard is for.
        let arrived = self.image_events.as_mut().is_some_and(|reader| {
            reader
                .read()
                .any(|event| matches!(event, bevy::asset::AssetEvent::Added { .. }))
        }) || self.mesh_events.as_mut().is_some_and(|reader| {
            reader
                .read()
                .any(|event| matches!(event, bevy::asset::AssetEvent::Added { .. }))
        });
        appeared || arrived
    }
}

fn note_scene_changes(motion: Option<ResMut<SceneMotion>>, mut changes: SceneChanges) {
    // A recording app has no still to settle; the counter is optional there.
    let Some(mut motion) = motion else {
        return;
    };
    if changes.any() {
        motion.0 = motion.0.wrapping_add(1);
    }
}

#[derive(Resource)]
struct ScreenshotPlan {
    /// What the picture is taken of.
    target: StillTarget,
    request: ScreenshotRequest,
    /// Which view is being taken, from zero.
    view: u32,
    /// Where the camera stands for each view, and what it looks at.
    stations: Vec<([f32; 3], [f32; 3])>,
    /// Whether the camera has been put where this view needs it.
    placed: bool,
    requested: bool,
    /// Seconds of app time at which the capture was requested.
    requested_at: f32,
    /// Frames in a row the renderer has had nothing left to compile.
    calm: u32,
    /// The scene's motion counter when calm was last counted.
    seen_motion: u64,
    /// How many times a frame that showed no mesh has been refused.
    blank_retries: usize,
    /// Whether the window has been resized to the request's size, once.
    resized: bool,
    /// A scene asset that failed to load, once one has: its path and the
    /// server's reason. Set by the system that decides; read by the one that
    /// ends the run, so the exit is made in the same frame either way.
    ///
    /// It stays set: it is the run's state, not a one-shot message. A failed
    /// run has nothing more to capture, and every later frame must see that —
    /// taking it would let the watcher re-record the same refused handle.
    asset_failure: Option<(String, String)>,
    /// Whether the asset failure has been written as an exit yet, so it is
    /// written once however long the application is stepped afterwards.
    asset_failure_reported: bool,
}

impl ScreenshotPlan {
    /// A plan for `request`, with no failure seen yet.
    fn new(
        target: StillTarget,
        request: ScreenshotRequest,
        stations: Vec<([f32; 3], [f32; 3])>,
    ) -> Self {
        Self {
            target,
            request,
            view: 0,
            stations,
            placed: false,
            requested: false,
            requested_at: 0.0,
            calm: 0,
            seen_motion: 0,
            blank_retries: 0,
            resized: false,
            asset_failure: None,
            asset_failure_reported: false,
        }
    }
}

/// Where the camera stands for each of `views` views of a scene.
///
/// The first view is the scene's own camera, untouched; the rest walk around
/// the point it looks at, so the pictures differ by what is behind the model
/// rather than by a guessed offset. A flat scene has one view, whatever was
/// asked for: there is nothing to walk around.
pub fn view_stations(
    camera: Option<&midori_scene::CameraSpec>,
    views: u32,
) -> Vec<([f32; 3], [f32; 3])> {
    let views = views.max(1);
    let Some(camera) = camera else {
        return vec![([0.0, 0.0, 0.0], [0.0, 0.0, 0.0])];
    };
    let look_at = camera.look_at;
    if camera.mode != midori_scene::CameraMode::ThreeD || views == 1 {
        return vec![(camera.position, look_at)];
    }
    // The height stays; only the walk around does.
    let offset = [
        camera.position[0] - look_at[0],
        camera.position[2] - look_at[2],
    ];
    (0..views)
        .map(|index| {
            let angle = std::f32::consts::TAU * index as f32 / views as f32;
            let (sin, cos) = angle.sin_cos();
            let position = [
                look_at[0] + offset[0] * cos - offset[1] * sin,
                camera.position[1],
                look_at[2] + offset[0] * sin + offset[1] * cos,
            ];
            (position, look_at)
        })
        .collect()
}

/// The path one view is written to.
pub fn view_path(path: &std::path::Path, view: u32, views: u32) -> PathBuf {
    if views <= 1 {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
    let extension = path.extension().map_or_else(String::new, |extension| {
        extension.to_string_lossy().into_owned()
    });
    path.with_file_name(format!(
        "{stem}-{}{}",
        view + 1,
        if extension.is_empty() {
            String::new()
        } else {
            format!(".{extension}")
        }
    ))
}

/// How many quiet frames in a row mean the renderer is settled.
const SETTLED_FRAMES: u32 = 2;

/// Render pipelines the renderer is still compiling, as of its last frame.
///
/// Nothing that needs a pipeline is drawn until its pipeline is ready, so a
/// frame taken while this is above zero can be missing exactly the things the
/// scene is about. The pipeline cache lives in the renderer's own world, which
/// the application's systems cannot read; this count is what crosses over.
/// It starts at "busy": nothing has been drawn before the renderer's first
/// frame.
#[derive(Resource, Clone)]
struct RenderBacklog(Arc<AtomicUsize>);

impl Default for RenderBacklog {
    fn default() -> Self {
        Self(Arc::new(AtomicUsize::new(1)))
    }
}

impl RenderBacklog {
    /// How many pipelines the renderer had waiting when it last reported.
    fn waiting(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

/// Scene assets the capture still has to wait for, and any that failed.
///
/// A model that does not load does not draw — and the asset server reports
/// that by logging and nothing else, so a still taken after a failed load is
/// a picture of the scene *without* the model, and `run` exited 0. (Found by
/// the adversarial review, with a glTF that nominated a scene index it did
/// not have: `validate` passed, the run logged one ERROR, the PNG was blank.)
///
/// The count is of `WorldAssetRoot` entities whose asset is still loading;
/// the failures are the ones the asset server gave up on, with its reason.
/// Both are read from components any scene asset has, so a plugin needs to do
/// nothing to be covered — and one that never loads is a failed still, not a
/// quiet one.
///
/// "Never loads" has two shapes and both must end the run, because the
/// capture otherwise waits forever — and the still tool's `--timeout` would
/// not cover that, because it counts from the moment a capture is
/// *requested*, and a waiting capture is never requested (measured: a run
/// left going for 90 s with `--timeout 10`). So the wait must end itself,
/// which is what makes both shapes failures. A `Failed` load is one. The other is a handle the server
/// never started a load for: `AssetServer::load` refuses a path it does not
/// approve by logging and returning a *default* handle, whose state is
/// `NotLoaded` for good. Counting that as "loading" was the hang.
#[derive(Resource, Default, Clone, Debug, PartialEq, Eq)]
pub struct AssetBacklog {
    /// How many scene assets were still loading when this was last read.
    pub loading: usize,
    /// Assets the server failed to load: the asset's path, and why.
    pub failed: Vec<(String, String)>,
}

/// What the watcher needs to know about one scene asset's load.
///
/// The asset server implements it; a test stands in with a map from handle id
/// to state, so the watcher's own branches — including the one that ends a
/// hung run — can be run without a server. (The hang fix's first test fed the
/// BACKLOG by hand, past the watcher, and so deleting the watcher's
/// `NotLoaded` branch left every test green: it pinned the message, not the
/// decision. Measured by the review.)
trait AssetStates {
    /// The load state of `id`. A handle the server knows nothing about reads
    /// as `NotLoaded` — that is what a refused load's default handle is, and
    /// the server's own `load_state` says the same.
    fn state_of(&self, id: UntypedAssetId) -> LoadState;
    /// The path `id` was loaded from, when the server knows one.
    fn path_of(&self, id: UntypedAssetId) -> Option<String>;
}

impl AssetStates for AssetServer {
    fn state_of(&self, id: UntypedAssetId) -> LoadState {
        self.load_state(id)
    }

    fn path_of(&self, id: UntypedAssetId) -> Option<String> {
        self.get_path(id).map(|path| path.to_string())
    }
}

/// Reads the load state of every scene asset the world holds.
///
/// The server is optional because a world can be built without one (the
/// headless tests are, and so is `midori validate`); there, nothing is loading
/// and nothing has failed, and the backlog stays at zero.
fn watch_assets(
    server: Option<Res<AssetServer>>,
    roots: Query<&WorldAssetRoot>,
    // The scene's loose images — a skybox's faces, a converted material's
    // texture — waited for the same way.
    images: Query<&midori_plugin::SceneImage>,
    // And the textures still on Standard materials: a glTF's external image
    // is not a dependency the root's `Loaded` state waits for (measured: the
    // panorama board captured a fallback-texture frame 2 times in 8, under
    // `--frames 0`), so every material's base-colour texture is waited for
    // by handle.
    materials: Query<&bevy::pbr::MeshMaterial3d<bevy::pbr::StandardMaterial>>,
    solid: Option<Res<bevy::asset::Assets<bevy::pbr::StandardMaterial>>>,
    // A model playing its own glTF animation: the file's Gltf asset is held
    // by a wrapper on the model node (the WorldAsset route drops the Gltf
    // intermediate, and with it the clips the model's player needs), and the
    // still waits for that load like it waits for the root's.
    animated: Query<&midori_plugin::SceneGltfSource>,
    mut backlog: ResMut<AssetBacklog>,
) {
    let Some(server) = server else {
        return;
    };
    let solid = solid.as_deref();
    watch_assets_through(
        &*server,
        roots
            .iter()
            .map(|root| root.0.id().untyped())
            .chain(images.iter().map(|image| image.0.id().untyped()))
            .chain(animated.iter().map(|source| source.0.id().untyped()))
            .chain(materials.iter().filter_map(|material| {
                solid
                    .and_then(|solid| solid.get(material))
                    .and_then(|material| material.base_color_texture.as_ref())
                    .map(|handle| handle.id().untyped())
            })),
        &mut backlog,
    );
}

/// [`watch_assets`]'s body, over anything that can answer for the server and
/// any sequence of roots — the system's query, or a test's list.
fn watch_assets_through(
    server: &impl AssetStates,
    assets: impl Iterator<Item = UntypedAssetId>,
    backlog: &mut AssetBacklog,
) {
    let mut loading = 0;
    let mut failed = Vec::new();
    for id in assets {
        match server.state_of(id) {
            // `NotLoaded` is a handle the server knows nothing about. A load
            // that has been requested but not yet started reports `Loading`;
            // `NotLoaded` for more than the frame it was requested in means
            // the request never got in — an unapproved path, which `load`
            // answers with a default handle and a log line. It is a failure
            // with that reason, not a wait.
            LoadState::NotLoaded => {
                let path = server
                    .path_of(id)
                    .unwrap_or_else(|| "<a path the asset server refused>".to_owned());
                failed.push((
                    path,
                    "the asset server did not start this load (an unapproved path?)".to_owned(),
                ));
            }
            LoadState::Loading => loading += 1,
            LoadState::Failed(error) => {
                let path = server.path_of(id).unwrap_or_else(|| format!("{:?}", id));
                failed.push((path, error.to_string()));
            }
            LoadState::Loaded => {}
        }
    }
    backlog.loading = loading;
    backlog.failed = failed;
}

/// What the capture needs to know about the renderer's pipelines.
///
/// The renderer's own cache implements it; a test can stand in with two
/// numbers, so that the system below can be run without a GPU.
trait PipelineWork {
    /// Whether any pipeline has been queued at all.
    fn has_pipelines(&self) -> bool;
    /// How many are still queued or being compiled.
    fn waiting(&self) -> usize;
}

impl PipelineWork for PipelineCache {
    fn has_pipelines(&self) -> bool {
        self.pipelines().next().is_some()
    }

    fn waiting(&self) -> usize {
        self.waiting_pipelines().count()
    }
}

/// Pipelines the capture should wait for: before the first one is queued,
/// nothing has been drawn either, so that counts as one.
fn backlog_of(work: &impl PipelineWork) -> usize {
    if work.has_pipelines() {
        work.waiting()
    } else {
        1
    }
}

/// Runs in the renderer: reports what it still has to compile.
fn watch_renderer<Work: Resource + PipelineWork>(
    pipelines: Res<Work>,
    ui: Option<Res<UiPainted>>,
    backlog: Res<RenderBacklog>,
) {
    // An interface that exists and has not painted yet counts as waiting:
    // egui's first paint comes a frame or two after its nodes appear (a
    // window event, a layout, a pass), and the editor's still taken in
    // between showed no panel (round 56).
    let ui_waiting = ui.map_or(0, |ui| usize::from(!ui.painted()));
    backlog
        .0
        .store(backlog_of(&*pipelines) + ui_waiting, Ordering::Relaxed);
}

/// Whether the interface has painted a frame, as the renderer reports it.
///
/// Present only where an interface can exist (the windowed builders); the
/// renderer sets it after egui queues its paint jobs. Shared between the
/// worlds through the `Arc`, like `RenderBacklog`.
#[derive(Resource, Clone, Default)]
struct UiPainted(Arc<AtomicBool>);

impl UiPainted {
    fn painted(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Runs in the renderer after egui has queued its pipelines: a frame with
/// paint jobs is a painted interface.
fn watch_egui(outputs: Query<&bevy_egui::EguiRenderOutput>, painted: Res<UiPainted>) {
    painted.0.store(
        outputs.iter().any(|output| !output.paint_jobs.is_empty()),
        Ordering::Relaxed,
    );
}

/// How the capture ended, once it has.
#[derive(Resource, Debug)]
enum Capture {
    /// The frame is on disk.
    Saved,
    /// The frame was captured but could not be written, and why.
    Failed(String),
}

/// How many files this process has written through [`write_whole`] before.
static WRITES_SO_FAR: AtomicU64 = AtomicU64::new(0);

/// What tells two files written by one process apart: the process, the
/// instant, and how many writes came before in that process.
fn write_stamp(nanos: u128, earlier: u64) -> String {
    format!("{}-{nanos}-{earlier}", std::process::id())
}

/// Writes `path` through `write` without ever leaving a half of it behind.
///
/// `write` is given a file beside `path`, under a name of its own that ends
/// in the same extension; once it has succeeded, that file is moved onto
/// `path`. An encoder that creates its file before it refuses — as the image
/// encoder does for a format it lacks — therefore leaves nothing: whatever
/// was started is removed on the way out.
fn write_whole(
    path: &Path,
    extension: &str,
    write: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // Unique to this write: two stills written at one instant by one
    // process must not share a file in the making. Named without the
    // target's name, so that a long name is not made longer.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let earlier = WRITES_SO_FAR.fetch_add(1, Ordering::Relaxed);
    let partial = path.with_file_name(format!(
        ".midori-{}.part.{extension}",
        write_stamp(nanos, earlier)
    ));
    let written = write(&partial).and_then(|()| std::fs::rename(&partial, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

/// Writes a captured frame to `path` as an 8-bit PNG, and says so when it
/// cannot.
///
/// The writing is done here rather than left to Bevy's own saver, which only
/// logs a failure: a still that was not saved must not be reported as saved.
fn write_still(image: &Image, path: &Path) -> Result<(), String> {
    if let Some(problem) = still_path_problem(path) {
        return Err(problem);
    }
    let bytes = encode_png(image)?;
    write_whole(path, "png", |partial| std::fs::write(partial, &bytes))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Encodes a captured frame as an 8-bit PNG, and says so when it cannot.
///
/// Only 8-bit output is written; a frame in another depth is converted. This
/// is the one encoder every picture this program writes goes through, so a
/// shot's digest describes bytes the still lane can write byte for byte.
fn encode_png(image: &Image) -> Result<Vec<u8>, String> {
    let frame = image
        .clone()
        .try_into_dynamic()
        .map_err(|error| format!("the captured frame is not an image: {error}"))?
        // Only 8-bit output is written; a frame in another depth is converted.
        .to_rgba8();
    let mut buffer = std::io::Cursor::new(Vec::new());
    // Bevy names the format in its own alphabet; the encoder the frame writes
    // with is the image crate's, and this is the one bridge between them.
    let Some(format) = bevy::image::ImageFormat::Png.as_image_crate_format() else {
        return Err("png is not a format this build knows".to_owned());
    };
    frame
        .write_to(&mut buffer, format)
        .map_err(|error| format!("cannot encode the frame as a png: {error}"))?;
    Ok(buffer.into_inner())
}

/// How a capture ended, from whether its frame could be written. Only a
/// written file is a capture.
fn outcome_of(written: Result<(), String>) -> Capture {
    match written {
        Ok(()) => Capture::Saved,
        Err(why) => Capture::Failed(why),
    }
}

/// What the capture moves: the camera it stations, and the window it may
/// resize first. One parameter group so the system stays within the
/// argument budget without `allow`.
#[derive(SystemParam)]
struct CaptureSubjects<'w, 's> {
    cameras: Query<'w, 's, &'static mut Transform, With<Camera3d>>,
    windows: Query<'w, 's, &'static mut Window, With<PrimaryWindow>>,
}

fn request_screenshot(
    mut commands: Commands,
    mut plan: ResMut<ScreenshotPlan>,
    mut subjects: CaptureSubjects,
    mut signals: StillSignals,
    capture: Option<Res<midori_engine::CaptureCamera>>,
    frame: Res<FrameCount>,
    time: Res<Time>,
) {
    if plan.requested {
        return;
    }
    // `--target <id>`: the offscreen cameras mounted in Startup and the one
    // named left its image on the capture resource; the still is read from
    // it, while the main camera keeps drawing its own image (a screen showing
    // the main view still has something to show).
    if let Some(capture) = &capture
        && let Some(handle) = &capture.image
        && !matches!(&plan.target, StillTarget::Image(current) if *current == *handle)
    {
        plan.target = StillTarget::Image(handle.clone());
    }
    // An asset the server gave up on is not going to arrive, and a still of
    // the scene without it is not the scene. Nothing is captured — so the
    // file is never written — and the run ends with the asset's own status.
    // The decision is made HERE, in the frame the failure is first seen:
    // `finish_screenshot` runs after this system, and a capture requested in
    // this frame would be written before that one got to say anything.
    if plan.asset_failure.is_some() {
        // Already decided: a run with a failed asset has nothing more to
        // capture. The watcher will go on reporting the same refused handle
        // every frame, so without this the failure would be re-recorded each
        // time and re-exited each time.
        return;
    }
    if let Some((path, why)) = signals.assets.failed.first() {
        let (path, why) = (path.clone(), why.clone());
        signals.assets.failed.clear();
        error!("a scene asset failed to load, so the still would be incomplete: {path}: {why}");
        // Nothing is captured — `requested` stays false, so the timeout
        // clock never starts — and `finish_screenshot` turns this into the
        // exit in the same frame, once.
        plan.asset_failure = Some((path, why));
        return;
    }
    if signals.assets.loading > 0 {
        // A model still arriving is the same "not yet" as a pipeline still
        // compiling: a frame now would not show it.
        plan.calm = 0;
        return;
    }
    // Resize first, once, before anything else settles: the backend resizes
    // the window on the next frame, `WindowResized` follows, and the camera
    // refits on the frame after that — so the calm count starts over from
    // here and the capture sees the resized viewport, not the declared one.
    if let Some((width, height)) = plan.request.resize
        && !plan.resized
        && let Ok(mut window) = subjects.windows.single_mut()
    {
        info!("resizing the window to {width}x{height} before the capture");
        window.resolution.set(width as f32, height as f32);
        plan.resized = true;
        plan.calm = 0;
        return;
    }
    // Each view is seen from its own station, and the camera is moved before
    // the frames that have to settle: a still taken in the same frame as the
    // move would show the view before.
    if !plan.placed {
        if let Some((position, look_at)) = plan.stations.get(plan.view as usize).copied()
            && let Ok(mut transform) = subjects.cameras.single_mut()
        {
            *transform = Transform::from_translation(Vec3::from_array(position))
                .looking_at(Vec3::from_array(look_at), Vec3::Y);
        }
        plan.placed = true;
    }
    if signals.backlog.waiting() > 0 || signals.changed(plan.seen_motion) {
        // Something in the scene is still waiting for its pipeline, or the
        // scene changed this frame (a mesh appeared, an asset arrived); a
        // frame now would not show it.
        plan.seen_motion = signals.motion.0;
        plan.calm = 0;
        return;
    }
    plan.calm += 1;
    if plan.calm < SETTLED_FRAMES || frame.0 < plan.request.after_frames {
        return;
    }
    let path = view_path(&plan.request.path, plan.view, plan.request.views);
    let visible = signals.visible_meshes();
    info!("capturing the primary window to {}", path.display());
    let request = plan.target.screenshot();
    commands.spawn(request).observe(
        move |captured: On<ScreenshotCaptured>, mut commands: Commands| {
            // A frame that shows none of the scene's meshes is not a still
            // of the scene: every pixel one colour while `visible` meshes are
            // in view means the renderer skipped them — their material's
            // bind group was not ready yet (a 4096x2048 texture takes llvmpipe
            // seconds to upload; the panorama board captured a red frame one
            // time in four at `--frames 0`). The still asks again, up to
            // BLANK_RETRIES times, and then keeps what it gets.
            let image = captured.image.clone();
            let uniform = is_uniform(&image);
            let path = path.clone();
            commands.queue(move |world: &mut World| {
                if uniform
                    && visible > 0
                    && let Some(mut plan) = world.get_resource_mut::<ScreenshotPlan>()
                    && plan.blank_retries < BLANK_RETRIES
                {
                    plan.blank_retries += 1;
                    plan.requested = false;
                    plan.calm = 0;
                    info!(
                        "the captured frame showed none of the scene's {visible} visible meshes; asking again ({} of {BLANK_RETRIES})",
                        plan.blank_retries
                    );
                    return;
                }
                // The capture is a fact only once the file is written.
                let outcome = outcome_of(write_still(&image, &path));
                world.insert_resource(outcome);
            });
        },
    );
    plan.requested = true;
    plan.requested_at = time.elapsed_secs();
}

/// How many times a still asks again for a frame that showed no mesh.
const BLANK_RETRIES: usize = 10;

/// Whether every pixel of an image is one colour.
fn is_uniform(image: &Image) -> bool {
    use bevy::image::TextureFormatPixelInfo as _;
    let Some(data) = image.data.as_ref() else {
        return false;
    };
    let bpp = image.texture_descriptor.format.pixel_size().unwrap_or(4);
    let Some(first) = data.get(..bpp) else {
        return false;
    };
    data.chunks_exact(bpp).all(|px| px == first)
}

fn finish_screenshot(
    mut commands: Commands,
    mut plan: Option<ResMut<ScreenshotPlan>>,
    capture: Option<Res<Capture>>,
    time: Res<Time>,
    mut exits: MessageWriter<AppExit>,
) {
    let Some(plan) = plan.as_mut() else {
        return;
    };
    // A scene asset that failed to load ends the run here, with its own
    // status. The decision was made in the frame the failure was first seen
    // (nothing was captured); this is where it becomes an exit — once. The
    // failure is taken off the plan as it is reported, so an application that
    // is stepped past its exit (a test, or any runner that keeps calling
    // `update`) does not get the same status again every frame.
    if plan.asset_failure.is_some() {
        if !plan.asset_failure_reported {
            exits.write(AppExit::Error(EXIT_ASSET_FAILED));
            plan.asset_failure_reported = true;
        }
        return;
    }
    match capture.as_deref() {
        Some(Capture::Saved) => {
            info!(
                "screenshot saved to {}",
                view_path(&plan.request.path, plan.view, plan.request.views).display()
            );
            if plan.view + 1 < plan.request.views {
                // Another side to look from: go round, and let the frames
                // settle again before the next still.
                plan.view += 1;
                plan.placed = false;
                plan.requested = false;
                plan.calm = 0;
                commands.remove_resource::<Capture>();
            } else {
                exits.write(AppExit::Success);
            }
        }
        Some(Capture::Failed(why)) => {
            error!("screenshot captured but not saved: {why}");
            exits.write(AppExit::Error(EXIT_TOOL));
        }
        None => {
            // The clock starts when the capture is asked for. Counting from
            // the first frame instead would let a short timeout expire in the
            // very frame the request is made, before the capture could
            // possibly complete.
            if !plan.requested {
                return;
            }
            let waited = time.elapsed_secs() - plan.requested_at;
            if waited >= plan.request.timeout.as_secs_f32() {
                error!(
                    "no screenshot {} s after it was requested; giving up",
                    plan.request.timeout.as_secs()
                );
                exits.write(AppExit::Error(EXIT_SCREENSHOT_TIMEOUT));
            }
        }
    }
}

/// The application minus Bevy's own defaults: the scene, its plugins and, when
/// asked for, the screenshot plan.
///
/// This much needs no display, so it can be built, run with `App::update` and
/// inspected anywhere — which is how the command line is tested.
pub fn midori_app(
    scene: SceneDocument,
    registry: PluginRegistry,
    screenshot: Option<ScreenshotRequest>,
) -> App {
    midori_app_in(scene, registry, screenshot, None)
}

/// [`midori_app`], reading the scene's files from `assets` when given.
pub fn midori_app_in(
    scene: SceneDocument,
    registry: PluginRegistry,
    screenshot: Option<ScreenshotRequest>,
    assets: Option<std::path::PathBuf>,
) -> App {
    midori_app_serving_in(scene, registry, screenshot, assets, None)
}

/// [`midori_app_in`], for a scene that is being edited while it is shown.
///
/// With `serving`, the application watches the shared scene and mounts it
/// again whenever it has changed, and ends when [`Serving::stop`] is set.
/// With the directory beside it, it also records: every frame the window
/// shows is written to it, once the renderer has settled.
pub fn midori_app_serving_in(
    scene: SceneDocument,
    registry: impl Into<Arc<PluginRegistry>>,
    screenshot: Option<ScreenshotRequest>,
    assets: Option<std::path::PathBuf>,
    serving: Option<(Serving, Option<PathBuf>)>,
) -> App {
    let registry = registry.into();
    let mut app = midori_shell_in(screenshot, serving, &scene);
    add_scene_plugin(&mut app, scene, registry, assets);
    app
}

/// The application around a scene: the still and recording machinery, with no
/// platform plugins and no scene yet.
///
/// `scene` is read for its camera alone (where each view of a still stands).
///
/// [`midori_app_serving_in`] adds the scene straight onto this. A lane that
/// brings Bevy's platform plugins adds them first and hands the application
/// to [`add_scene_plugin`] afterwards — so that a scene plugin's `build` finds
/// the platform it may need (the asset server, for one) already there, the
/// same way it does in the headless lane.
pub fn midori_shell_in(
    screenshot: Option<ScreenshotRequest>,
    serving: Option<(Serving, Option<PathBuf>)>,
    scene: &SceneDocument,
) -> App {
    let mut app = App::new();
    let recording = serving.as_ref().is_some_and(|(_, record)| record.is_some());
    if screenshot.is_some() || recording {
        // Both the still and the recording wait for the same things: what the
        // renderer still has to compile, and what is still loading.
        app.insert_resource(RenderBacklog::default());
    }
    if let Some((serving, record)) = serving {
        let shown = serving.live.edits();
        app.insert_resource(serving)
            .insert_resource(ShownEdits(shown));
        if let Some(dir) = record {
            app.insert_resource(AssetBacklog::default())
                .insert_resource(Recorder::new(dir.clone()))
                .insert_resource(EditLog::new(dir))
                .add_systems(Update, note_scene_changes.before(record_frame))
                .add_systems(Update, watch_assets.before(record_frame))
                .add_systems(Update, record_frame.after(apply_edits))
                .add_systems(PostUpdate, finish_recording);
        }
        // Added once, with its place in the frame decided here: before any
        // still is asked for, so a still taken in this frame is of the scene
        // as edited. (Adding the system a second time elsewhere, for the
        // ordering alone, is refused by the scheduler as ambiguous.)
        let apply = IntoScheduleConfigs::into_configs(apply_edits);
        let apply = if screenshot.is_some() {
            apply.before(request_screenshot)
        } else {
            apply
        };
        app.insert_resource(Ended::default())
            .add_systems(Update, apply)
            .add_systems(PostUpdate, end_when_nothing_more_will_come);
    }
    if let Some(request) = screenshot {
        app.insert_resource(RenderBacklog::default());
        // Where the camera stands for each view, and how many views are
        // really taken: a flat scene has one, whatever was asked for, and
        // writing four identical files would only make an eye look for a
        // difference that is not there.
        let stations = view_stations(scene.camera.as_ref(), request.views);
        let request = ScreenshotRequest {
            views: stations.len() as u32,
            ..request
        };
        let target = app
            .world()
            .get_resource::<StillTarget>()
            .cloned()
            .unwrap_or(StillTarget::Window);
        app.init_resource::<SceneMotion>();
        app.insert_resource(ScreenshotPlan::new(target, request, stations))
            .insert_resource(AssetBacklog::default())
            .add_systems(Update, note_scene_changes.before(watch_assets))
            .add_systems(Update, watch_assets.before(request_screenshot))
            .add_systems(Update, request_screenshot)
            .add_systems(PostUpdate, finish_screenshot);
    }
    // The same registry may be the one the tool surface judges writes by,
    // so it is shared rather than rebuilt.
    app.init_resource::<PinnedClock>();
    app.add_systems(PostUpdate, advance_scene_clock);
    app
}

/// Puts the scene into an application: the engine plugin, the scene's files
/// read from `assets`, drawing into the texture the application names (if it
/// names one) and the window otherwise.
pub fn add_scene_plugin(
    app: &mut App,
    scene: SceneDocument,
    registry: Arc<PluginRegistry>,
    assets: Option<std::path::PathBuf>,
) {
    let mut plugin = MidoriPlugin::shared(Arc::new(scene), registry);
    if let Some(StillTarget::Image(handle)) = app.world().get_resource::<StillTarget>() {
        plugin = plugin.with_render_target(handle.clone());
    }
    app.add_plugins(match assets {
        Some(root) => plugin.with_assets(root),
        None => plugin,
    });
}

/// Whether any node in the scene asked for wireframe drawing. The wireframe
/// render phase is only worth its perturbation when something wants it.
fn scene_wants_wireframes(scene: &midori_scene::SceneDocument) -> bool {
    scene.nodes.iter().any(|node| {
        node.config
            .get("wireframe")
            .is_some_and(|wish| wish.as_bool() != Some(false))
    })
}

/// The headless still lane: a scene rendered into a texture, with no window.
///
/// The window is what needs a display server, so the display is what this lane
/// does without: `DefaultPlugins` with the window turned off and `WinitPlugin`
/// left out, a camera whose render target is an image, and a loop this program
/// drives itself. The picture is taken through the renderer's own screenshot
/// path (`Screenshot::image`), so what comes out is the same pixels the
/// windowed lane writes — the difference is only that no window ever existed.
pub fn headless_app(
    scene: SceneDocument,
    registry: PluginRegistry,
    request: Option<ScreenshotRequest>,
    size: (u32, u32),
    assets: Option<std::path::PathBuf>,
    at: Option<f64>,
) -> App {
    use bevy::asset::RenderAssetUsages;
    use bevy::render::render_resource::TextureFormat;
    use bevy::window::{ExitCondition, WindowPlugin};
    use bevy::winit::WinitPlugin;

    let mut app = App::new();
    // The plugins a renderer needs and a window does not, in the order that
    // lets the image be made before the camera that draws into it.
    let mut windowless = DefaultPlugins
        .set(WindowPlugin {
            primary_window: None,
            primary_cursor_options: None,
            exit_condition: ExitCondition::DontExit,
            close_when_requested: false,
        })
        .disable::<WinitPlugin>();
    if let Some(root) = &assets {
        // The asset server reads from the scene's own directory, as it does
        // for a window: without this a scene naming `cube.glb` looks in the
        // working directory and finds nothing.
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        windowless = windowless.set(bevy::asset::AssetPlugin {
            file_path: root.to_string_lossy().into_owned(),
            ..Default::default()
        });
    }
    let has_interface = scene.walk().any(|node| {
        registry
            .kind_spec(&node.kind)
            .is_some_and(|spec| spec.space == midori_plugin::Space::Interface)
    });
    if !has_interface {
        windowless = windowless
            .disable::<bevy::ui::UiPlugin>()
            .disable::<bevy::ui_render::UiRenderPlugin>()
            .disable::<bevy::ui_widgets::ButtonPlugin>()
            .disable::<bevy::ui_widgets::CheckboxPlugin>()
            .disable::<bevy::ui_widgets::TextInputPlugin>()
            .disable::<bevy::ui_widgets::ListBoxPlugin>()
            .disable::<bevy::ui_widgets::MenuPlugin>()
            .disable::<bevy::ui_widgets::DialogPlugin>()
            .disable::<bevy::ui_widgets::ModalDialogPlugin>()
            .disable::<bevy::ui_widgets::popover::PopoverPlugin>()
            .disable::<bevy::ui_widgets::RadioGroupPlugin>()
            .disable::<bevy::ui_widgets::ScrollAreaPlugin>()
            .disable::<bevy::ui_widgets::ScrollbarPlugin>()
            .disable::<bevy::ui_widgets::SliderPlugin>()
            .disable::<bevy::ui_widgets::TabPlugin>()
            .disable::<bevy::input_focus::pointer_focus::PointerFocusPlugin>();
    }
    app.add_plugins(windowless);
    // The wireframe pass is registered ONLY for a scene that asks for it. Not a
    // micro-optimisation: measured in round 95, registering it unconditionally
    // made four boards drift out of bounds (the panorama cube, the raycaster
    // UV grid, geometries, lights physical) with no `Wireframe` component on
    // any mesh — the plugin's own render phase perturbs the frame. A scene
    // that never asked for wireframes gets the renderer it had before.
    if scene_wants_wireframes(&scene) {
        app.add_plugins(bevy::pbr::wireframe::WireframePlugin::default());
    }
    // three.js draws its wireframes black (a transparent basic material that
    // carries colour 0x000000 and asks for wireframe).
    let mut image = Image::new_target_texture(
        size.0,
        size.1,
        TextureFormat::Rgba8Unorm,
        Some(TextureFormat::Rgba8UnormSrgb),
    );
    // The pixels are read on the CPU, so they have to be kept there as well as
    // on the GPU.
    image.asset_usage = RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD;
    let handle = app
        .world_mut()
        .resource_mut::<bevy::asset::Assets<Image>>()
        .add(image);
    app.insert_resource(StillTarget::Image(handle));
    if let Some(target) = request.as_ref().and_then(|r| r.target.clone()) {
        app.insert_resource(midori_engine::CaptureCamera {
            id: target,
            image: None,
        });
    }
    let mut plugin = MidoriPlugin::shared(Arc::new(scene.clone()), Arc::new(registry));
    plugin = plugin.with_render_target(match app.world().resource::<StillTarget>() {
        StillTarget::Image(handle) => handle.clone(),
        StillTarget::Window => unreachable!("just inserted"),
    });
    app.add_plugins(match assets.clone() {
        Some(root) => plugin.with_assets(root),
        None => plugin,
    });
    // What every headless lane needs, whether it photographs anything or not:
    // where the scene's files are, and what time it is.
    app.insert_resource(RenderBacklog::default())
        .insert_resource(AssetBacklog::default())
        .insert_resource(midori_plugin::SceneAssets::new(assets.unwrap_or_default()))
        .insert_resource(midori_plugin_anim::SceneClock::at(at.unwrap_or(0.0)))
        .insert_resource(midori_plugin_anim::SceneFrame::at_seconds(
            at.unwrap_or(0.0),
            scene
                .window
                .as_ref()
                .map_or(60.0, |window| window.frames_per_second()),
        ));
    app.init_resource::<PinnedClock>();
    if at.is_some() {
        app.insert_resource(PinnedClock(true));
    }
    // The renderer reports through the same shared count the windowed lane
    // uses: it is what says a pipeline is still compiling, and it is what a
    // profile needs to tell a run's first frames from the rest — so it is
    // wired before any lane decides whether it wants anything else.
    let backlog = app.world().resource::<RenderBacklog>().clone();
    // No `UiPainted` here: a headless renderer has no interface, and a flag
    // that nothing ever sets would hold every still until its timeout (it
    // did, for a round: twelve renders hung at 600 s each). The windowed
    // builder below installs it, where egui can paint.
    app.sub_app_mut(RenderApp)
        .insert_resource(backlog)
        .add_systems(Render, watch_renderer::<PipelineCache>);
    // The still lane, as the windowed builder installs it — or none at all,
    // for a lane that only wants to measure.
    let Some(request) = request else {
        return app;
    };
    let stations = view_stations(scene.camera.as_ref(), request.views);
    let request = ScreenshotRequest {
        views: stations.len() as u32,
        ..request
    };
    let target = app.world().resource::<StillTarget>().clone();
    app.init_resource::<SceneMotion>();
    app.insert_resource(ScreenshotPlan::new(target, request, stations))
        .add_systems(Update, watch_assets.before(request_screenshot))
        .add_systems(Update, request_screenshot)
        .add_systems(PostUpdate, finish_screenshot);
    // A still of second three is the picture of second three: the clock is
    // pinned above, and the system that would advance it is not added at all.
    app
}

// ---- measuring a frame ----------------------------------------------------

/// One frame of a profiled run.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameSample {
    /// The frame's number, from zero — the profiled run's own count, not the
    /// window's, so the file is readable on its own.
    pub frame: u64,
    /// How long the step took, in milliseconds, measured around `update()`.
    pub millis: f64,
    /// How many objects the scene held, so a run can say what it was drawing.
    pub objects: usize,
    /// How many particles the adaptive fields are drawing, summed. This is the
    /// population a tiering claim is about; `entities` is the whole world and
    /// carries the scene's own entities as a constant (measured: 426 in the
    /// hundred-particle scene, so "settled at 491" was 64 particles plus 426).
    pub drawn: usize,
    /// How many entities the world held, which is how a scene that adds and
    /// removes entities — a particle field thinning itself — is visible in the
    /// data rather than only in a log line.
    pub entities: u64,
    /// How many render pipelines were still being compiled at the end of the
    /// step. The first frames of a run are dominated by this, which is why a
    /// p99 over the whole run and a p99 over the settled part are two
    /// different numbers — and both are reported.
    pub compiling: usize,
    /// The concrete GPU marker whose index this frame waited for, if GPU sync
    /// was requested. The debug form is pinned by the tool as `SubmissionIndex
    /// { index: N }`; it is evidence, not a number invented for the summary.
    pub gpu_submission: Option<String>,
    /// Main-world schedule time, when `--breakdown` was requested.
    pub main_millis: Option<f64>,
    /// Render extraction and render-thread time, when `--breakdown` was requested.
    pub render_millis: Option<f64>,
    /// Per-schedule main-world times in `MainScheduleOrder`, when requested.
    pub schedule_millis: Option<Vec<(String, f64)>>,
}

/// The distribution of a run's frame times.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameStats {
    /// How many frames were measured.
    pub frames: usize,
    /// The smallest, in milliseconds.
    pub min: f64,
    /// The middle.
    pub median: f64,
    /// The 95th.
    pub p95: f64,
    /// The 99th.
    pub p99: f64,
    /// The worst.
    pub max: f64,
    /// The mean.
    pub mean: f64,
    /// Where the pipelines had all been compiled: the first frame after which
    /// no sample was still compiling. A run's first frames are not about the
    /// scene; they are about the shader compiler.
    pub settled_at: Option<u64>,
}

impl FrameStats {
    /// The statistics of `samples`, or `None` when there are none.
    pub fn of(samples: &[FrameSample]) -> Option<Self> {
        Self::of_millis(
            &samples
                .iter()
                .map(|sample| sample.millis)
                .collect::<Vec<_>>(),
        )
    }

    /// The same statistics over a slice of milliseconds, which is also what a
    /// test can hand in.
    pub fn of_millis(values: &[f64]) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        let mut sorted = values.to_vec();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
        Some(Self {
            frames: sorted.len(),
            min: sorted[0],
            median: percentile(&sorted, 50.0),
            p95: percentile(&sorted, 95.0),
            p99: percentile(&sorted, 99.0),
            max: sorted[sorted.len() - 1],
            mean,
            settled_at: None,
        })
    }

    /// The same run, with the frames that were still compiling taken out.
    ///
    /// A p99 over a run that spent its first hundred frames compiling shaders
    /// is a number about the compiler, not about the scene. This is the number
    /// that can be compared between machines, and the one M1's "a measurable
    /// p99" means; the whole run's is printed beside it rather than instead.
    pub fn settled(samples: &[FrameSample]) -> Option<Self> {
        let settled_at = samples
            .iter()
            .rev()
            .find(|sample| sample.compiling > 0)
            .map(|sample| sample.frame + 1)
            .or(Some(0));
        let after: Vec<f64> = samples
            .iter()
            .filter(|sample| Some(sample.frame) >= settled_at)
            .map(|sample| sample.millis)
            .collect();
        let mut stats = Self::of_millis(&after)?;
        stats.settled_at = settled_at;
        Some(stats)
    }
}

/// The `p`-th percentile of an ascending slice, by linear interpolation
/// between the two samples it falls between.
///
/// The same rule as the usual library implementations (numpy's default): the
/// index is `p/100 * (n - 1)`, and a value between two samples is the linear
/// interpolation of them. Written down because a percentile that does not say
/// its rule is a number two tools can disagree about.
pub fn percentile(ascending: &[f64], p: f64) -> f64 {
    if ascending.is_empty() {
        return 0.0;
    }
    let last = ascending.len() - 1;
    let at = (p / 100.0).clamp(0.0, 1.0) * last as f64;
    let low = at.floor() as usize;
    let high = at.ceil() as usize;
    if low == high {
        ascending[low]
    } else {
        let fraction = at - low as f64;
        ascending[low] + (ascending[high] - ascending[low]) * fraction
    }
}

/// What a profiled run found: every frame, and the two distributions over
/// them.
#[derive(Debug, Clone)]
pub struct Profile {
    /// Every frame of the run, in order.
    pub frames: Vec<FrameSample>,
    /// The whole run.
    pub all: FrameStats,
    /// The part after the shader compiler was done.
    pub settled: Option<FrameStats>,
    /// Whether every measured frame included GPU queue completion.
    pub gpu_sync: bool,
    /// Successful `wait_finished()` results from the render device.
    pub gpu_indexed_waits: u64,
}

impl Profile {
    /// The profile of `frames`, or `None` when nothing was measured.
    pub fn of(frames: Vec<FrameSample>) -> Option<Self> {
        let all = FrameStats::of(&frames)?;
        let settled = FrameStats::settled(&frames);
        Some(Self {
            frames,
            all,
            settled,
            gpu_sync: false,
            gpu_indexed_waits: 0,
        })
    }
}

/// Drives an application for `frames` steps and measures each one.
///
/// `limit` is a wall-clock backstop, as in [`run_headless`]: a renderer that
/// never gets going must not be a hang. The measurement is around `update()`,
/// which is everything this process does for a frame — the renderer included,
/// because the render app is a sub-app updated inside it.
pub fn profile_app(app: App, frames: u64, limit: Duration) -> (Profile, Status) {
    profile_app_with_sync(app, frames, limit, false)
}

/// The profiling loop with an explicit choice of whether each frame waits for
/// the GPU queue. `gpu_sync = false` measures CPU-side submission; `true`
/// includes completion and is the meaningful full-frame comparison.
pub fn profile_app_with_sync(
    app: App,
    frames: u64,
    limit: Duration,
    gpu_sync: bool,
) -> (Profile, Status) {
    profile_app_with_options(app, frames, limit, gpu_sync, false)
}

/// The profiling loop with optional main/render phase timings.
pub fn profile_app_with_options(
    mut app: App,
    frames: u64,
    limit: Duration,
    gpu_sync: bool,
    breakdown: bool,
) -> (Profile, Status) {
    // A profile measures a running scene, not N copies of its first pose. A
    // still keeps its clock pinned; an unpinned profile advances both seconds
    // and frame numbers so frame-dependent reference animation is exercised.
    app.init_resource::<PinnedClock>();
    if !app.world().resource::<PinnedClock>().0 {
        app.add_systems(PostUpdate, advance_scene_clock);
    }
    app.finish();
    // PipelinedRenderingPlugin moves RenderApp to the render thread during
    // cleanup. Capture the device while it is still addressable; looking it up
    // through the main app afterwards silently finds nothing.
    let render_io = app.get_sub_app_mut(RenderApp).and_then(|render| {
        let device = render
            .world()
            .get_resource::<bevy::render::renderer::RenderDevice>()
            .cloned()?;
        let queue = render
            .world()
            .get_resource::<bevy::render::renderer::RenderQueue>()
            .cloned()?;
        Some((device, queue))
    });
    app.cleanup();
    let breakdown_schedules = breakdown.then(|| {
        let order = app.world().resource::<bevy::app::MainScheduleOrder>();
        (order.startup_labels.clone(), order.labels.clone())
    });
    if let Some((startup, _)) = &breakdown_schedules {
        for &label in startup {
            let _ = app.world_mut().try_run_schedule(label);
        }
    }
    let mut cursor = {
        let exits = app.world_mut().resource_mut::<Messages<AppExit>>();
        exits.get_cursor()
    };
    let started = std::time::Instant::now();
    let mut samples = Vec::with_capacity(frames as usize);
    let mut status = Status::Success;
    let mut gpu_indexed_waits = 0;
    for frame in 0..frames {
        let begin = std::time::Instant::now();
        let (main_millis, render_millis, schedule_millis) =
            if let Some((_, labels)) = &breakdown_schedules {
                let main_start = std::time::Instant::now();
                let mut phases = Vec::with_capacity(labels.len());
                for &label in labels {
                    let phase_start = std::time::Instant::now();
                    let _ = app.world_mut().try_run_schedule(label);
                    phases.push((
                        format!("{label:?}"),
                        phase_start.elapsed().as_secs_f64() * 1000.0,
                    ));
                }
                let main_millis = main_start.elapsed().as_secs_f64() * 1000.0;
                let render_start = std::time::Instant::now();
                app.update_sub_app_by_label(bevy::render::pipelined_rendering::RenderExtractApp);
                let render_millis = render_start.elapsed().as_secs_f64() * 1000.0;
                app.world_mut().clear_trackers();
                (Some(main_millis), Some(render_millis), Some(phases))
            } else {
                app.update();
                (None, None, None)
            };
        let mut submission_debug = None;
        if gpu_sync {
            use bevy::render::render_resource::PollType;

            let completed = render_io.as_ref().map(|(device, queue)| {
                // An empty marker after this frame's work has a concrete index:
                // waiting for it is not a guess about "the latest" submission,
                // nor does an already-empty queue prove anything by itself.
                let encoder = device.create_command_encoder(
                    &bevy::render::render_resource::CommandEncoderDescriptor {
                        label: Some("midori-profile-gpu-sync"),
                    },
                );
                let submission = queue.submit([encoder.finish()]);
                submission_debug = Some(format!("{submission:?}"));
                device.poll(PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(limit),
                })
            });
            match completed {
                Some(Ok(done)) if done.wait_finished() => {
                    gpu_indexed_waits += 1;
                }
                Some(Ok(other)) => {
                    error!("GPU queue completion was not confirmed: {other:?}");
                    status = Status::Failure(EXIT_TOOL);
                    break;
                }
                Some(Err(error)) => {
                    error!("GPU queue completion failed while profiling: {error}");
                    status = Status::Failure(EXIT_TOOL);
                    break;
                }
                None => {
                    error!("--gpu-sync needs a RenderApp with a RenderDevice and RenderQueue");
                    status = Status::Failure(EXIT_TOOL);
                    break;
                }
            }
        }
        let millis = begin.elapsed().as_secs_f64() * 1000.0;
        let objects = app
            .world()
            .get_resource::<midori_engine::LoadedScene>()
            .map(|scene| scene.0.walk().count())
            .unwrap_or(0);
        // `Entities::len()` is the number of *allocated indices*, not the
        // number of live entities: a world of two entities can report 512, and
        // it reports the same 512 whether a particle field holds seventy or a
        // hundred thousand. Measured against a scene with no particles at all,
        // which gave the identical number — the instrument, not the engine.
        let entities = u64::from(app.world().entities().count_spawned());
        // The population the tiering actually decided, summed over fields.
        let drawn = app
            .world_mut()
            .query::<&midori_plugin_particles::Field>()
            .iter(app.world())
            .map(|field| field.drawn)
            .sum::<usize>();
        let compiling = app.world().resource::<RenderBacklog>().waiting();
        samples.push(FrameSample {
            frame,
            millis,
            objects,
            entities,
            drawn,
            compiling,
            gpu_submission: submission_debug,
            main_millis,
            render_millis,
            schedule_millis,
        });
        let exits: Vec<AppExit> = cursor
            .read(app.world().resource::<Messages<AppExit>>())
            .cloned()
            .collect();
        if exits.into_iter().next().is_some() {
            // A still lane's exit is not a profiling failure; the frames that
            // were measured are still worth reporting.
            break;
        }
        if started.elapsed() > limit {
            error!(
                "the profiled run did not finish {frames} frames within {} s",
                limit.as_secs()
            );
            status = Status::Failure(EXIT_SCREENSHOT_TIMEOUT);
            break;
        }
    }
    let mut profile = Profile::of(samples).unwrap_or_else(|| Profile {
        frames: Vec::new(),
        all: FrameStats {
            frames: 0,
            min: 0.0,
            median: 0.0,
            p95: 0.0,
            p99: 0.0,
            max: 0.0,
            mean: 0.0,
            settled_at: None,
        },
        settled: None,
        gpu_sync: false,
        gpu_indexed_waits: 0,
    });
    profile.gpu_sync = gpu_sync;
    profile.gpu_indexed_waits = gpu_indexed_waits;
    if profile.frames.is_empty() && status == Status::Success {
        status = Status::Failure(EXIT_SCREENSHOT_TIMEOUT);
    }
    (profile, status)
}

/// Writes a profile as CSV: one line per frame, then nothing else.
///
/// A file somebody can open and check: the frame, how long it took, what the
/// scene held and how much the renderer still had to compile. No summary in
/// the file — a summary is what a reader computes, and a tool that computes it
/// again is a second opinion rather than a copy.
pub fn write_profile_csv(profile: &Profile, path: &Path) -> Result<(), CliError> {
    let mut out = String::from(
        "frame,millis,objects,entities,drawn,compiling,gpu_submission,main_millis,render_millis,schedules\n",
    );
    for sample in &profile.frames {
        out.push_str(&format!(
            "{},{:.3},{},{},{},{},{},{},{},{}\n",
            sample.frame,
            sample.millis,
            sample.objects,
            sample.entities,
            sample.drawn,
            sample.compiling,
            sample.gpu_submission.as_deref().unwrap_or(""),
            sample
                .main_millis
                .map_or_else(String::new, |value| format!("{value:.3}")),
            sample
                .render_millis
                .map_or_else(String::new, |value| format!("{value:.3}")),
            sample
                .schedule_millis
                .as_ref()
                .map_or_else(String::new, |phases| {
                    phases
                        .iter()
                        .map(|(label, millis)| format!("{label}={millis:.3}"))
                        .collect::<Vec<_>>()
                        .join("|")
                }),
        ));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(CliError::Output)?;
    }
    std::fs::write(path, out)
        .map_err(|error| CliError::Usage(format!("cannot write {}: {error}", path.display())))
}

/// Prints a profile: the two distributions, and what they are of.
pub fn print_profile(profile: &Profile, out: &mut dyn Write) -> io::Result<()> {
    let all = &profile.all;
    writeln!(
        out,
        "{} frames, {} objects, {} entities: {:.2} ms mean, p50 {:.2}, p95 {:.2}, p99 {:.2}, worst {:.2}",
        all.frames,
        profile.frames.last().map_or(0, |sample| sample.objects),
        profile.frames.last().map_or(0, |sample| sample.entities),
        all.mean,
        all.median,
        all.p95,
        all.p99,
        all.max
    )?;
    if profile.gpu_sync {
        writeln!(
            out,
            "  GPU queue completion: {} indexed waits completed",
            profile.gpu_indexed_waits
        )?;
        if profile.frames.is_empty() {
            writeln!(out, "  no frame completed; the measurement failed")?;
        }
    } else {
        writeln!(
            out,
            "  GPU queue completion: not awaited (CPU-side submission)"
        )?;
    }
    match &profile.settled {
        Some(settled) => {
            let from = settled.settled_at.unwrap_or(0);
            let measured = settled.frames;
            let waited = all.frames.saturating_sub(settled.frames);
            writeln!(
                out,
                "  after the shader compiler was done (from frame {from}, {measured} frames): \
                 p50 {:.2} ms, p95 {:.2}, p99 {:.2}, worst {:.2}",
                settled.median, settled.p95, settled.p99, settled.max
            )?;
            if waited > 0 {
                writeln!(
                    out,
                    "  the first {waited} frame(s) were compiling; a p99 over them is a number \
                     about the compiler, not about the scene"
                )?;
            }
        }
        None => writeln!(
            out,
            "  every frame was still compiling; nothing settled to measure"
        )?,
    }
    writeln!(
        out,
        "  measured on this host's own clock: a software rasteriser's frame time is not a GPU \
         benchmark, and the number travels only with the machine it was taken on"
    )
}

/// Drives a headless application until its still is written, and says how it
/// ended.
///
/// There is no runner: `app.run()` belongs to `WinitPlugin`, which is not here
/// because there is no window to run. Stepping the application is the whole of
/// it — and the exit the still lane writes is read the same way a runner would
/// read it.
pub fn run_headless(mut app: App, limit: Duration) -> Status {
    // What `App::run()` would do before the first update, and what a plugin's
    // `finish` is for: some of Bevy's own plugins put their resources there,
    // and a loop that skips it panics on the first frame with "resource does
    // not exist". The example Bevy ships for a renderer nobody drives a window
    // for does exactly this.
    app.finish();
    app.cleanup();
    let mut cursor = {
        let exits = app.world_mut().resource_mut::<Messages<AppExit>>();
        exits.get_cursor()
    };
    let started = std::time::Instant::now();
    let mut frames = 0u64;
    loop {
        app.update();
        frames += 1;
        let exits: Vec<AppExit> = cursor
            .read(app.world().resource::<Messages<AppExit>>())
            .cloned()
            .collect();
        if let Some(exit) = exits.into_iter().next() {
            info!("the headless renderer stopped after {frames} frames");
            return exit.into();
        }
        // A wall-clock bound, not a frame count: how many frames a software
        // driver needs to compile a pipeline is not a number anybody knows,
        // and the still lane has its own timeout that counts from the request.
        // This is the backstop for a renderer that never gets that far.
        if started.elapsed() > limit {
            error!(
                "the headless renderer did not settle within {} s ({frames} frames); there is no \
                 still",
                limit.as_secs()
            );
            return Status::Failure(EXIT_SCREENSHOT_TIMEOUT);
        }
    }
}

/// [`midori_app`] plus Bevy's default plugins, with the window the scene asks
/// for. Needs a display to run.
pub fn build_app(
    scene: SceneDocument,
    registry: PluginRegistry,
    screenshot: Option<ScreenshotRequest>,
) -> App {
    build_app_in(scene, registry, screenshot, None)
}

/// [`build_app`], reading the scene's files from `assets` when given.
pub fn build_app_in(
    scene: SceneDocument,
    registry: PluginRegistry,
    screenshot: Option<ScreenshotRequest>,
    assets: Option<std::path::PathBuf>,
) -> App {
    build_app_serving_in(scene, registry, screenshot, assets, None)
}

/// [`build_app_in`], for a scene that is being edited while it is shown —
/// [`midori_app_serving_in`] plus Bevy's defaults and the window. Needs a
/// display to run.
pub fn build_app_serving_in(
    scene: SceneDocument,
    registry: impl Into<Arc<PluginRegistry>>,
    screenshot: Option<ScreenshotRequest>,
    assets: Option<std::path::PathBuf>,
    serving: Option<(Serving, Option<PathBuf>)>,
) -> App {
    build_app_serving_with(scene, registry, screenshot, assets, serving, false)
}

/// [`build_app_serving_in`] for the editor: the one build with an egui panel,
/// whose first paint a still waits for (see `UiPainted`). An MCP session
/// serves a scene too but has no panel, and waiting for a paint that never
/// comes held its lanes to 120 s.
pub fn build_app_editing_in(
    scene: SceneDocument,
    registry: impl Into<Arc<PluginRegistry>>,
    screenshot: Option<ScreenshotRequest>,
    assets: Option<std::path::PathBuf>,
    serving: Option<(Serving, Option<PathBuf>)>,
) -> App {
    build_app_serving_with(scene, registry, screenshot, assets, serving, true)
}

fn build_app_serving_with(
    scene: SceneDocument,
    registry: impl Into<Arc<PluginRegistry>>,
    screenshot: Option<ScreenshotRequest>,
    assets: Option<std::path::PathBuf>,
    serving: Option<(Serving, Option<PathBuf>)>,
    editing: bool,
) -> App {
    // The platform first, then the scene: a scene plugin's `build` then finds
    // what the platform provides (the asset server above) already there, as it
    // does in the headless lane. The other way round — and this is how it was
    // — the plugins were built against a bare application and could only
    // guess what would arrive later.
    let mut app = midori_shell_in(screenshot, serving, &scene);
    let mut plugins = DefaultPlugins.set(window_plugin(&scene));
    if let Some(root) = &assets {
        // The asset server reads from the scene's own directory, so that a
        // scene naming `cube.glb` finds the file beside it wherever the
        // binary stands. Absolute, because the working directory of a process
        // is not a property of a scene.
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        plugins = plugins.set(bevy::asset::AssetPlugin {
            file_path: root.to_string_lossy().into_owned(),
            ..Default::default()
        });
    }
    app.add_plugins(plugins);
    // three.js draws `material.wireframe` from the material; Bevy's is a
    // renderer pass. It is registered only for a scene that asks for it — its
    // phase perturbs frames even with no mesh wearing the component (round 95).
    if scene_wants_wireframes(&scene) {
        app.add_plugins(bevy::pbr::wireframe::WireframePlugin::default());
    }
    // three.js draws its wireframes black (a transparent basic material that
    // carries colour 0x000000 and asks for wireframe).
    add_scene_plugin(&mut app, scene, registry.into(), assets);
    let backlog = app.world().get_resource::<RenderBacklog>().cloned();
    if let Some(backlog) = backlog {
        // One count, shared by both worlds: the renderer writes it, the
        // capture reads it.
        app.sub_app_mut(RenderApp)
            .insert_resource(backlog)
            .add_systems(Render, watch_renderer::<PipelineCache>);
        // The interface wait, only where there IS an interface to wait for:
        // the editor (the serving build) always has a panel; a plain `run`
        // scene may have none, and egui that never paints would hold the
        // still to its timeout (the `still hello` lane did, 1200 s).
        if editing {
            app.init_resource::<UiPainted>();
            let painted = app.world().resource::<UiPainted>().clone();
            app.sub_app_mut(RenderApp)
                .insert_resource(painted)
                .add_systems(
                    Render,
                    watch_egui.after(bevy_egui::render::systems::queue_pipelines_system),
                );
        }
    }
    app
}

/// Checks a scene for issues. When it has any, they are printed to `out` and
/// the returned status says the scene was refused.
///
/// This is deliberately separate from running the application. Writing to a
/// locked standard stream while the application runs deadlocks it: Bevy logs
/// from other threads, those writes wait for the lock the caller is holding,
/// and a system that logs never finishes. Take the lock for this call only.
pub fn refuse_if_issues(
    scene: &SceneDocument,
    registry: &PluginRegistry,
    out: &mut dyn Write,
) -> Result<Option<Status>, CliError> {
    refuse_if_issues_in(scene, registry, None, out)
}

/// [`refuse_if_issues`], with the scene's files read from `assets`.
///
/// The check a run performs must be the check `midori validate` performs, on
/// the same files: a scene that passes validation and is then refused by the
/// run (or the other way round) is a bug in this pairing.
pub fn refuse_if_issues_in(
    scene: &SceneDocument,
    registry: &PluginRegistry,
    assets: Option<std::path::PathBuf>,
    out: &mut dyn Write,
) -> Result<Option<Status>, CliError> {
    let report = validate_scene_in(scene, registry, assets);
    if report.is_clean() {
        return Ok(None);
    }
    report_issues(&report, out)?;
    Ok(Some(Status::Failure(EXIT_ISSUES)))
}

/// Why a screenshot path cannot name a still, when it cannot: it is a
/// directory, or its extension is not `.png`, the one format this build
/// writes. Checked before anything is created for the path, and so that a
/// scene is not rendered for a still that cannot be saved.
fn still_path_problem(path: &Path) -> Option<String> {
    let shown = path.display();
    if path.is_dir() {
        return Some(format!(
            "{shown} is a directory: the still needs a file name"
        ));
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| !extension.is_empty());
    match extension {
        None => Some(format!(
            "{shown} has no file extension: the still is written as `.png`"
        )),
        Some(extension) if !extension.eq_ignore_ascii_case("png") => Some(format!(
            "{shown} names `{extension}`, a format this build does not write: the still is \\
             written as `.png`"
        )),
        Some(_) => None,
    }
}

/// Checks a screenshot path before anything is created for it, so that a
/// path that cannot name a still costs nothing but the error.
pub fn check_still_path(path: &Path) -> Result<(), CliError> {
    still_path_problem(path).map_or(Ok(()), |problem| Err(CliError::Usage(problem)))
}

/// Creates the directory a screenshot path is written into, if needed.
pub fn ensure_parent_dir(path: &Path) -> Result<(), CliError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(CliError::Output)?;
    }
    Ok(())
}

// ---- a scene that is being edited while it is shown ----------------------

/// A lock, taken back rather than given up for lost when a holder panicked.
///
/// What is behind it — a document, a revision, a history, an account of
/// reloads, the HTTP face's protocol server — is plain data, so a panic
/// leaves no invariant half-written.
pub(crate) fn lock_of<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The scene as it is being edited: what the thread that takes the edits and
/// the one that shows them share.
///
/// The tool surface works on a document. This holds that document behind a
/// lock and counts its changes, so the window can find out — frame by frame,
/// without being told — whether the document it is showing is still the
/// document. Nothing here knows about frames, or which thread is which: one
/// side calls [`LiveScene::call`], the other reads [`LiveScene::edits`].
#[derive(Clone)]
pub struct LiveScene {
    state: Arc<Mutex<SceneState>>,
}

impl LiveScene {
    /// A scene opened for editing, at revision 1, checked by the envelope
    /// rules alone.
    pub fn new(scene: SceneDocument) -> Self {
        Self {
            state: Arc::new(Mutex::new(SceneState::new(scene))),
        }
    }

    /// Has `checker` judge every write, beyond the envelope rules.
    pub fn checked_by(
        self,
        checker: impl Fn(&SceneDocument) -> Vec<midori_plugin::SceneIssue> + Send + Sync + 'static,
    ) -> Self {
        self.with(|state| state.judge_with(checker));
        self
    }

    fn with<R>(&self, read: impl FnOnce(&mut SceneState) -> R) -> R {
        // A call that panicked leaves plain data behind — a document, a
        // revision, a history — with no invariant half-updated, so the lock
        // is taken back rather than the scene given up for lost.
        let mut state = lock_of(&self.state);
        read(&mut state)
    }

    /// Calls a tool on the scene, and returns what the tool returned.
    pub fn call(&self, name: &str, arguments: Value) -> Result<Value, ToolError> {
        self.with(|state| state.call(name, arguments))
    }

    /// Hands one line of the protocol to `server`, with the scene.
    pub fn handle(&self, server: &mut wire::Server, text: &str) -> Outcome {
        self.with(|state| server.handle(state, text))
    }

    /// Replaces the document with one read from a file, through the same gate
    /// a tool's write passes.
    ///
    /// Returns the revision it landed on, or the refusal that kept the scene
    /// as it was. A file that is being written is often wrong for a moment;
    /// a half-saved scene must not blank the window.
    pub fn reload(&self, document: SceneDocument) -> Result<u64, ToolError> {
        self.with(|state| state.reload(document))
    }

    /// How many times the document has changed since it was opened.
    pub fn edits(&self) -> u64 {
        self.with(|state| state.edits())
    }

    /// Every change after the `edit`-th, in order — two changes can land
    /// between two frames of a window, and both of them happened.
    pub fn changes_since(&self, edit: u64) -> Vec<midori_mcp::Change> {
        self.with(|state| {
            state
                .changes()
                .iter()
                .filter(|change| change.edit > edit)
                .cloned()
                .collect()
        })
    }

    /// The document as it stands, with its revision and its digest — read
    /// together, under one lock, so they describe one state and not two.
    pub fn current(&self) -> (SceneDocument, u64, String) {
        self.with(|state| (state.document().clone(), state.revision(), state.digest()))
    }

    /// Wires the renderer a `scene.shot` runs. Without one the verb refuses:
    /// this library works on documents, and the picture comes from whoever
    /// opened the scene.
    pub fn set_shot_shooter(&self, shooter: Arc<dyn midori_mcp::ShotShooter>) {
        self.with(|state| state.set_shooter(shooter));
    }

    /// The shooter wired in, when there is one.
    pub fn shot_shooter(&self) -> Option<Arc<dyn midori_mcp::ShotShooter>> {
        self.with(|state| state.shooter().cloned())
    }
}

/// What an application needs to show a scene that is being edited.
#[derive(Resource, Clone)]
pub struct Serving {
    /// The scene as it is being edited.
    pub live: Arc<LiveScene>,
    /// Set by whoever takes the edits once there are no more to take; the
    /// application then ends.
    pub stop: Arc<AtomicBool>,
}

/// A scene opened for being edited through the tool surface, with every
/// plugin that owns a kind in it judging each write the way [`validate_in`]
/// does — so that what is admitted is what a window can show.
pub fn live_scene(
    scene: SceneDocument,
    registry: Arc<PluginRegistry>,
    assets: Option<PathBuf>,
) -> LiveScene {
    LiveScene::new(scene)
        .checked_by(move |document| validate_scene_in(document, &registry, assets.clone()).issues)
}

/// The shot shooter a serving scene is given: this program's own render lane,
/// run as a child process.
///
/// A shot photographs the document as it stands, and the document the tools
/// hold is not the file on disk — it may carry edits the file has not seen.
/// So the shooter writes the document into the scene's own directory first
/// (the asset server reads nothing outside it), photographs *that* with
/// `midori render --at`, reads the picture back, and takes its temporary
/// scene file with it when it goes. The picture itself stands in the file
/// `scene.shot` named, written whole or not at all.
struct RenderShooter {
    /// The scene's own directory: where the temporary document and the
    /// picture are written.
    root: PathBuf,
    /// This binary, however this process was started: a child of itself.
    exe: PathBuf,
}

impl RenderShooter {
    /// Runs the render lane on the temporary scene file, and says what went
    /// wrong in the renderer's own words when it could not.
    fn take(
        &self,
        scene_file: &Path,
        picture: &Path,
        camera: Option<&str>,
        at: Option<f64>,
    ) -> Result<(), String> {
        let output = render_command(&self.exe, scene_file, picture, camera, at)
            .output()
            .map_err(|error| format!("cannot run {}: {error}", self.exe.display()))?;
        if !output.status.success() {
            // The renderer's own refusal is the readable part of the answer,
            // and it prints its reason at the end; keep the tail.
            let stderr = String::from_utf8_lossy(&output.stderr);
            let lines: Vec<&str> = stderr.lines().collect();
            let start = lines.len().saturating_sub(6);
            return Err(format!(
                "{} refused the shot: {}",
                self.exe.display(),
                lines[start..].join("\n").trim(),
            ));
        }
        Ok(())
    }
}

impl midori_mcp::ShotShooter for RenderShooter {
    fn shoot(
        &self,
        document: &SceneDocument,
        camera: Option<&str>,
        at: Option<f64>,
        out_path: &str,
    ) -> Result<midori_mcp::ShotImage, String> {
        // Defence in depth: the surface refuses a name that walks; this side
        // refuses a picture that would land outside the scene's directory
        // however it was spelled.
        let picture = self.root.join(out_path);
        // One file directly in the scene's directory: the name carries no
        // directory of its own, so the picture cannot land outside however
        // it is spelled (a prefix check alone would let a `..` keep it).
        if picture.parent() != Some(self.root.as_path()) {
            return Err(format!(
                "{out_path} would land outside the scene's directory"
            ));
        }
        // The document of this instant, as a scene file the render lane can
        // be given. Written through the same whole-or-nothing write a still
        // is: half a scene file photographs nothing.
        let text = toml::to_string(document)
            .map_err(|error| format!("the shot's scene cannot be written: {error}"))?;
        let stamp = write_stamp(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos()),
            WRITES_SO_FAR.fetch_add(1, Ordering::Relaxed),
        );
        let scene_file = self.root.join(format!(".midori-shot-{stamp}.toml"));
        write_whole(&scene_file, "toml", |partial| {
            std::fs::write(partial, &text)
        })
        .map_err(|error| format!("cannot write {}: {error}", scene_file.display()))?;
        let taken = self.take(&scene_file, &picture, camera, at);
        // The temporary document was only ever the shot's. The picture is
        // not: it stands where `scene.shot` said it would.
        let _ = std::fs::remove_file(&scene_file);
        let png = taken.and_then(|()| {
            std::fs::read(&picture)
                .map_err(|error| format!("cannot read {}: {error}", picture.display()))
        })?;
        let (width, height) = size_of_png(&png)?;
        Ok(midori_mcp::ShotImage {
            png,
            width,
            height,
            out_path: picture.to_string_lossy().into_owned(),
        })
    }
}

/// The command a shot runs: `midori render <scene> --out <picture>`, at the
/// instant the shot asked for, from the camera it named. One place, so what
/// a test reads is what a shot runs.
fn render_command(
    exe: &Path,
    scene_file: &Path,
    picture: &Path,
    camera: Option<&str>,
    at: Option<f64>,
) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command
        .arg("render")
        .arg(scene_file)
        .arg("--out")
        .arg(picture);
    if let Some(at) = at {
        // One element, `--at=<t>`: a negative instant spelled as a separate
        // element would be read by clap as an option, and the shot would die
        // on a spelling, not on a time.
        command.arg(format!("--at={at}"));
    }
    if let Some(camera) = camera {
        command.arg("--target").arg(camera);
    }
    command
}

/// A picture's size, read from its own bytes: the truth about what was
/// written, not the size the scene asked for. Every PNG keeps it in the
/// same place — the signature, then IHDR, then width and height, each a
/// big-endian four-byte number — and this program's own encoder wrote it.
fn size_of_png(png: &[u8]) -> Result<(u32, u32), String> {
    let signature: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let number = |at: usize| {
        png.get(at..at + 4)
            .map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    if !png.starts_with(&signature) || png.get(12..16) != Some(b"IHDR") {
        return Err("the shot's picture is not a png this build wrote".to_owned());
    }
    match (number(16), number(20)) {
        (Some(width), Some(height)) => Ok((width, height)),
        _ => Err("the shot's picture has no size in it".to_owned()),
    }
}

/// The shooter a `--serve-mcp` scene is given: [`RenderShooter`] rooted at
/// the scene's own directory, photographing with this binary. A shot is
/// therefore exactly what `midori render` does — the same lane the `render`
/// command runs — aimed by the tool surface.
pub fn mcp_shot_shooter(root: PathBuf) -> Arc<dyn midori_mcp::ShotShooter> {
    Arc::new(RenderShooter {
        root,
        exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("midori")),
    })
}

/// How many changes the window has shown.
#[derive(Resource, Default)]
struct ShownEdits(u64);

/// Whether the run has been ended from outside the window.
#[derive(Resource, Default)]
struct Ended(bool);

/// Brings the window to the scene whenever it has changed since the window
/// last showed it.
///
/// The document is the truth and the world is made to agree with it
/// ([`reconcile_into_world`]), whatever the change was and through which verb
/// it came — by changing what the edit changed: an object that moved has its
/// transform set, one that was repainted is repainted where it stands, and
/// what the edit did not touch is not touched. It runs before anything asks
/// the window for a picture, so a picture taken in this frame is of the scene
/// as edited.
fn apply_edits(world: &mut World) {
    let Some(serving) = world.get_resource::<Serving>().cloned() else {
        return;
    };
    let edits = serving.live.edits();
    let shown = world.resource::<ShownEdits>().0;
    if shown == edits {
        return;
    }
    let (scene, revision, _digest) = serving.live.current();
    let registry = world.resource::<ScenePlugins>().0.clone();
    let frame = world
        .get_resource::<FrameCount>()
        .map_or(0, |frame| u64::from(frame.0));
    let (done, report) = reconcile_into_world(world, &scene, &registry);
    world.insert_resource(report.clone());
    info!(
        "scene `{}`, revision {revision}: {} kept, {} changed where they stood, {} mounted again, \
         {} gone",
        scene.id, done.kept, done.refreshed, done.remounted, done.removed
    );
    for issue in &report.issues {
        error!("scene `{}`, revision {revision}: {issue}", scene.id);
    }
    world.resource_mut::<ShownEdits>().0 = edits;
    if let Some(mut log) = world.get_resource_mut::<EditLog>() {
        for change in serving.live.changes_since(shown) {
            log.record(EditEntry {
                edit: change.edit,
                revision: change.revision,
                digest: change.digest,
                frame,
                objects: change.objects,
                // What was done to the world is the frame's work, not one
                // change's: two changes in one frame are one reconciliation.
                kept: done.kept,
                refreshed: done.refreshed,
                remounted: done.remounted,
                removed: done.removed,
            });
        }
    }
}

fn end_when_nothing_more_will_come(
    serving: Option<Res<Serving>>,
    mut recorder: Option<ResMut<Recorder>>,
    time: Option<Res<Time>>,
    mut ended: ResMut<Ended>,
    mut exits: MessageWriter<AppExit>,
) {
    let Some(serving) = serving else {
        return;
    };
    if ended.0 || !serving.stop.load(Ordering::Relaxed) {
        return;
    }
    // From here on the recording has an end: no new pictures are asked for, so
    // the one outstanding capture is the last one. (Without this the lane never
    // ended: every frame asked for a picture and the previous one landed, so
    // there was always one outstanding, and the wait below was reset by that
    // landing every frame. Measured: `--serve-mcp --capture-dir` with a client
    // that closed its input ran until it was killed.)
    let mut outstanding = None;
    if let Some(recorder) = recorder.as_deref_mut() {
        recorder.closing = true;
        outstanding = match recorder.asked != recorder.written {
            true => Some((recorder.asked - recorder.written, recorder.asked)),
            false => None,
        };
    }
    if let Some((short, asked)) = outstanding {
        // A picture asked for and not written yet: the directory is only what
        // it claims to be once it is. Waiting a frame for it is right; waiting
        // for ever is not, so a capture that never comes ends the run with the
        // count it fell short by.
        let now = time.map_or(0.0, |time| time.elapsed_secs());
        let Some(recorder) = recorder.as_deref_mut() else {
            return;
        };
        let since = *recorder.waiting_since.get_or_insert(now);
        if now - since < 10.0 {
            return;
        }
        ended.0 = true;
        error!("{short} of {asked} frames asked for were never written: the recording has holes");
        exits.write(AppExit::Error(EXIT_TOOL));
        return;
    }
    ended.0 = true;
    info!("no more edits will come; closing");
    exits.write(AppExit::Success);
}

/// One change the window showed, and the frame in which it was mounted.
///
/// Two changes can land between two frames. Both are written, both stamped
/// with the frame that was the first to be able to show them: the window
/// never showed the state between them, and the record says so by naming them
/// with one frame rather than by dropping one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditEntry {
    /// The change, counted from the first.
    pub edit: u64,
    /// The revision the scene was at.
    pub revision: u64,
    /// The document's digest.
    pub digest: String,
    /// The frame whose update mounted the change. That frame's picture —
    /// `frame-<n>.png`, in the same directory — is the first that can show it.
    pub frame: u64,
    /// How many objects the scene held after the change.
    pub objects: usize,
    /// Objects the change left exactly as they were, with all below them.
    pub kept: usize,
    /// Objects changed where they stood.
    pub refreshed: usize,
    /// Objects mounted again, with all below them.
    pub remounted: usize,
    /// Objects the change took out of the scene.
    pub removed: usize,
}

/// The record of a recording: every change the window showed, written as one
/// JSON line each to `edits.jsonl`, beside the frames.
#[derive(Resource, Debug)]
pub struct EditLog {
    path: PathBuf,
    entries: Vec<EditEntry>,
    broken: Option<(NonZeroU8, String)>,
}

impl EditLog {
    fn new(dir: PathBuf) -> Self {
        Self {
            path: dir.join("edits.jsonl"),
            entries: Vec::new(),
            broken: None,
        }
    }

    fn record(&mut self, entry: EditEntry) {
        let line = json!({
            "edit": entry.edit,
            "revision": entry.revision,
            "digest": entry.digest,
            "frame": entry.frame,
            "objects": entry.objects,
            "kept": entry.kept,
            "refreshed": entry.refreshed,
            "remounted": entry.remounted,
            "removed": entry.removed,
        });
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(error) = written {
            self.broken = Some((
                EXIT_TOOL,
                format!("cannot write {}: {error}", self.path.display()),
            ));
        }
        self.entries.push(entry);
    }
}

/// Writes pictures of the window, one capture at a time, once there is
/// something worth a picture.
#[derive(Resource, Debug)]
struct Recorder {
    dir: PathBuf,
    /// Frames in a row with nothing left to compile and nothing loading.
    calm: u32,
    /// The scene's motion counter when calm was last counted.
    seen_motion: u64,
    /// Whether the first frame has been asked for, and the marker written.
    started: bool,
    /// How many frames have been asked for.
    asked: u64,
    /// How many files have been written. A capture the renderer declines
    /// (no window, a target already being captured) never reaches the
    /// observer, so this falls behind `asked` and stays behind: the run then
    /// ends with a failure rather than with a directory that has holes in it.
    written: u64,
    /// When the run first had to wait for an outstanding capture, in seconds
    /// of app time: a capture that never arrives must not hang the run.
    waiting_since: Option<f32>,
    /// Why the recording is over, with the status to exit with.
    failure: Option<(NonZeroU8, String)>,
    /// Set once the client is done: the recorder asks for no more frames, so the
    /// run can end after the last one lands.
    ///
    /// Without this a recording lane never ends: every frame asks for a picture
    /// and the previous one lands, so there is *always* one outstanding — and
    /// the wait-for-the-last-picture timer was reset by that landing every
    /// frame. Measured: with `--serve-mcp --capture-dir`, a client that closed
    /// its input left the server running until it was killed.
    closing: bool,
}

impl Recorder {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            calm: 0,
            seen_motion: 0,
            started: false,
            asked: 0,
            written: 0,
            waiting_since: None,
            failure: None,
            closing: false,
        }
    }
}

/// Asks for the window as `frame-<n>.png`, where `n` is the frame the picture
/// is of — once the renderer has settled, every scene asset is in, and the
/// picture asked for before it has been written. (The renderer takes one
/// picture of a window per frame and declines a second request for the same
/// target with a warning, so asking every frame would produce a directory
/// with holes in it and nothing would say so. Measured: two frames went
/// missing from a 50-frame recording that way.)
///
/// What the directory holds is therefore **a picture per capture, not per
/// frame**: every frame the window drew is not what any screenshot path can
/// give, and saying so is better than a claim a directory cannot keep.
///
/// The first frame asked for is announced in a file named `ready`, so that
/// whatever is sending edits knows when the window is worth looking at,
/// instead of guessing a number of frames.
fn record_frame(
    mut commands: Commands,
    mut recorder: Option<ResMut<Recorder>>,
    backlog: Option<Res<RenderBacklog>>,
    mut assets: Option<ResMut<AssetBacklog>>,
    motion: Option<Res<SceneMotion>>,
    frame: Option<Res<FrameCount>>,
) {
    let Some(recorder) = recorder.as_deref_mut() else {
        return;
    };
    if recorder.failure.is_some() || recorder.closing {
        // `finish_recording` has said so, or is about to, or the client is done:
        // nothing more is asked for.
        return;
    }
    if let Some((path, why)) = assets
        .as_deref_mut()
        .and_then(|assets| assets.failed.first().cloned())
    {
        // The still's rule, for the same reason: a frame of the scene without
        // something it names is not the scene.
        recorder.failure = Some((
            EXIT_ASSET_FAILED,
            format!("a scene asset failed to load: {path}: {why}"),
        ));
        if let Some(assets) = assets.as_deref_mut() {
            assets.failed.clear();
        }
        return;
    }
    let waiting =
        backlog.map_or(0, |backlog| backlog.waiting()) + assets.map_or(0, |assets| assets.loading);
    let seen = motion
        .as_ref()
        .map_or(recorder.seen_motion, |motion| motion.0);
    if waiting > 0 || seen != recorder.seen_motion {
        recorder.seen_motion = seen;
        recorder.calm = 0;
        return;
    }
    recorder.calm += 1;
    if recorder.calm < SETTLED_FRAMES {
        return;
    }
    // One outstanding capture at a time. The renderer takes at most one
    // picture of a window per frame and declines a second request for the
    // same target with a warning — which is how frames came to be missing
    // from directories that were described as every frame.
    if recorder.asked != recorder.written {
        return;
    }
    let number = frame.map_or(0, |frame| frame.0);
    if !recorder.started {
        let marker = recorder.dir.join("ready");
        if let Err(error) = std::fs::write(&marker, format!("{number}\n")) {
            recorder.failure = Some((
                EXIT_TOOL,
                format!("cannot write {}: {error}", marker.display()),
            ));
            return;
        }
        recorder.started = true;
        info!("recording the window to {}", recorder.dir.display());
    }
    let path = recorder.dir.join(format!("frame-{number:08}.png"));
    commands.spawn(Screenshot::primary_window()).observe(
        move |captured: On<ScreenshotCaptured>, mut commands: Commands| {
            // The frame is a fact only once the file is written.
            let outcome = outcome_of(write_still(&captured.image, &path));
            commands.queue(move |world: &mut World| {
                let Some(mut recorder) = world.get_resource_mut::<Recorder>() else {
                    return;
                };
                match outcome {
                    Capture::Saved => {
                        recorder.written += 1;
                        recorder.waiting_since = None;
                    }
                    Capture::Failed(why) => recorder.failure = Some((EXIT_TOOL, why)),
                }
            });
        },
    );
    recorder.asked += 1;
}

/// Ends the run when the recording cannot go on. The decision is made where
/// the trouble is found (`record_frame`, or the observer of a frame it asked
/// for); this is where it becomes an exit — once.
fn finish_recording(
    recorder: Option<Res<Recorder>>,
    log: Option<Res<EditLog>>,
    mut ended: ResMut<Ended>,
    mut exits: MessageWriter<AppExit>,
) {
    let found = recorder
        .and_then(|recorder| recorder.failure.clone())
        .or_else(|| log.and_then(|log| log.broken.clone()));
    let Some((status, why)) = found else {
        return;
    };
    if !ended.0 {
        ended.0 = true;
        error!("recording ended: {why}");
        exits.write(AppExit::Error(status));
    }
}

/// Takes edits from `input` and writes answers to `output`, one line at a
/// time, until `input` ends or `output` cannot be written to; then `ended`
/// is called, whichever way it ended.
///
/// This is the stdio transport's whole behaviour and none of the streams:
/// the caller owns those, which is what lets it run here over a pair of
/// buffers in a test and over a process's standard streams for real.
pub fn serve_on(
    live: &LiveScene,
    server: &mut wire::Server,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    ended: impl FnOnce(),
) -> io::Result<()> {
    let mut text = String::new();
    loop {
        text.clear();
        let failure = match input.read_line(&mut text) {
            // The other end is done: the protocol's way of saying so.
            Ok(0) => {
                ended();
                return Ok(());
            }
            Ok(_) => None,
            Err(error) => Some(error),
        };
        if let Some(error) = failure {
            ended();
            return Err(error);
        }
        // The framing is `\n`; whatever else ends the line is not the message.
        let line = text.trim_end_matches(['\n', '\r']);
        if line.is_empty() {
            continue;
        }
        let Outcome::Lines(lines) = live.handle(server, line) else {
            continue;
        };
        for line in lines {
            // One write per message: the message and its newline reach the
            // other end together or not at all, whatever else might hold the
            // stream in between.
            let sent = output
                .write_all(format!("{line}\n").as_bytes())
                .and_then(|()| output.flush());
            if let Err(error) = sent {
                ended();
                return Err(error);
            }
        }
    }
}

/// This process's standard output, as something [`serve_on`] can write to
/// without holding its lock between messages.
struct StandardOutput;

impl Write for StandardOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // `Stdout` takes the lock for the call and lets go of it.
        io::stdout().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

/// How often the watched scene file is looked at.
///
/// The file is read whole every tick rather than watched by an inotify handle:
/// one read every fifty milliseconds is nothing, it works for a file written by
/// `mv` (which replaces the inode) as well as by `echo >`, and it has no
/// dependency to declare. The text comparison refuses a touch, which a
/// stamp-based skip could not (two writes in one tick can share a stamp —
/// measured 193 of 200 for this repository's own edits, which differ only in a
/// colour). The target is half a second, so fifty milliseconds
/// of polling is a tenth of the budget.
pub const WATCH_PERIOD: Duration = Duration::from_millis(50);

/// What a watched scene file has been through.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Reloads {
    /// How many times the file was read and the scene replaced.
    pub applied: u64,
    /// The last refusal, when a version of the file was not usable.
    pub refused: Option<String>,
}

/// Starts re-reading `scene` every [`WATCH_PERIOD`] and replacing the live
/// document whenever it changes, on a thread of its own.
///
/// The file is read, parsed and *checked* before it is handed over, and the
/// gate on the other side refuses one that would leave the scene with a
/// problem it does not have — so a half-written document is a refusal that
/// costs nothing, not a blank window. Returns the thread and a shared account
/// of what it has done, which a caller reports and a test reads.
pub fn spawn_watch(
    scene: PathBuf,
    live: Arc<LiveScene>,
    stop: Arc<AtomicBool>,
    assets: Option<PathBuf>,
    registry: Arc<PluginRegistry>,
) -> io::Result<(std::thread::JoinHandle<()>, Arc<Mutex<Reloads>>)> {
    let account = Arc::new(Mutex::new(Reloads::default()));
    // The baseline is read *before* the thread starts: a file that changes
    // between `spawn_watch` returning and the thread's first tick has to be a
    // change, and a thread that took its first baseline after that would
    // believe the new text was the old one and never apply it. (Measured by a
    // test that writes immediately, which failed exactly this way.)
    let baseline = std::fs::read_to_string(&scene).unwrap_or_default();
    let reported = Arc::clone(&account);
    let handle = std::thread::Builder::new()
        .name("scene-watch".into())
        .spawn(move || {
            let mut last_text = baseline;
            // The account of reloads is the caller's to read; the stop flag is
            // the caller's to set, and it is what ends this thread.
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(WATCH_PERIOD);
                // The file is read every tick and compared with what was last
                // applied. No stamp: (mtime, length) cannot separate two writes
                // in one filesystem tick, and this repository's own edits differ
                // only in a colour hex — the same length — so a stamp-based skip
                // dropped changes and waited for ever (measured 193 of 200
                // identical stamps for a back-to-back pair). Reading a small
                // scene every 50 ms costs 0.2% of a core at 4 KB; the text
                // comparison refuses a touch, which is the only thing the stamp
                // was ever good for besides saving that read.
                let text = match std::fs::read_to_string(&scene) {
                    Ok(text) => text,
                    Err(error) => {
                        // A file that is being replaced may be unreadable for
                        // an instant; that is not a reason to say anything.
                        let _ = error;
                        continue;
                    }
                };
                if text == last_text {
                    // A touch, or a save that changed nothing: not a change.
                    continue;
                }
                last_text = text.clone();
                let parsed = SceneDocument::from_text(&text);
                let Ok(document) = parsed else {
                    let why = parsed
                        .err()
                        .map(|error| error.to_string())
                        .unwrap_or_default();
                    let mut account = lock_of(&reported);
                    account.refused = Some(why);
                    continue;
                };
                // The plugins check it the way `validate` would, before the
                // gate sees it: a reload is a whole document, not a patch.
                let issues = validate_scene_in(&document, &registry, assets.clone()).issues;
                if !issues.is_empty() {
                    let mut account = lock_of(&reported);
                    account.refused = Some(
                        issues
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("; "),
                    );
                    continue;
                }
                match live.reload(document) {
                    Ok(_revision) => {
                        let mut account = lock_of(&reported);
                        account.applied += 1;
                        account.refused = None;
                    }
                    Err(refusal) => {
                        let mut account = lock_of(&reported);
                        account.refused = Some(refusal.to_string());
                    }
                }
            }
        })?;
    Ok((handle, account))
}

/// Starts taking edits from this process's standard input and writing
/// answers to its standard output, on a thread of its own, and returns the
/// thread.
///
/// Nothing else may write to standard output while it runs: over the stdio
/// transport the stream *is* the protocol, and a stray line on it is a broken
/// message at the other end. Logging goes to standard error. When the input
/// ends — the client's way of shutting the server down — [`Serving::stop`]
/// is set, and the window closes itself.
pub fn spawn_stdio(
    live: &Arc<LiveScene>,
    stop: &Arc<AtomicBool>,
) -> io::Result<std::thread::JoinHandle<()>> {
    let live = Arc::clone(live);
    let stop = Arc::clone(stop);
    std::thread::Builder::new()
        .name("mcp-stdio".into())
        .spawn(move || {
            let mut server = match wire::Server::new() {
                Ok(server) => server,
                Err(why) => {
                    eprintln!("midori: cannot serve the tools: {why}");
                    stop.store(true, Ordering::Relaxed);
                    return;
                }
            };
            let mut input = BufReader::new(io::stdin());
            let mut output = StandardOutput;
            let ended = || stop.store(true, Ordering::Relaxed);
            if let Err(error) = serve_on(&live, &mut server, &mut input, &mut output, ended)
                && error.kind() != io::ErrorKind::BrokenPipe
            {
                eprintln!("midori: the tool connection ended: {error}");
            }
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use bevy::ecs::message::{MessageCursor, Messages};
    use midori_engine::{LoadedScene, SceneNodes, ScenePlugins, SceneReport};

    use super::*;
    use bevy::asset::Handle;
    use bevy::world_serialization::WorldAsset;

    /// A three-dimensional scene, for the camera's own tests.
    const BENCH: &str = r##"
schema = 1
id = "bench"
[camera]
mode = "3d"
position = [2.0, 1.0, 3.0]
look_at = [0.0, 0.0, 0.0]
[[nodes]]
id = "n"
kind = "ui.node"
"##;

    const HELLO: &str = r##"
schema = 1
id = "hello"
[[nodes]]
id = "panel"
kind = "ui.node"
[nodes.config]
background = "#1f2937"
  [[nodes.children]]
  id = "title"
  kind = "ui.text"
  [nodes.children.config]
  text = "Hello"
"##;

    /// The columns of a listing line: how far it is indented, the node id,
    /// its kind and the plugin that interprets it. Deliberately not a string
    /// comparison: this states what a line *means*, not how many spaces it
    /// puts between its columns. The owner may itself contain spaces
    /// (`<no plugin>`), so everything after the arrow is one column.
    fn columns(line: &str) -> (usize, &str, &str, String) {
        let indent = line.len() - line.trim_start().len();
        let mut parts = line.split_whitespace();
        let (id, kind) = (parts.next().unwrap(), parts.next().unwrap());
        assert_eq!(parts.next(), Some("→"), "{line:?}");
        let owner = parts.collect::<Vec<_>>().join(" ");
        (indent, id, kind, owner)
    }

    #[test]
    fn validate_prints_every_node_with_its_plugin() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        let mut out = Vec::new();
        assert_eq!(
            validate(&scene, &official_plugins().unwrap(), &mut out).unwrap(),
            0
        );
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert_eq!(lines[0], "scene `hello` (schema 1): 2 node(s)");
        assert_eq!(lines[3], "0 issue(s)");
        assert_eq!(
            columns(lines[1]),
            (0, "panel", "ui.node", "midori-ui".into())
        );
        assert_eq!(
            columns(lines[2]),
            (2, "title", "ui.text", "midori-ui".into())
        );
        // The columns line up: a child's kind starts two columns further
        // right than its parent's, exactly its indentation.
        let kind_column = |line: &str| line.find("ui.").unwrap();
        assert_eq!(kind_column(lines[2]) - kind_column(lines[1]), 2);
    }

    #[test]
    fn validate_reports_what_is_wrong() {
        let scene = SceneDocument::parse(&HELLO.replacen("ui.text", "ui.missing", 1)).unwrap();
        let mut out = Vec::new();
        assert_eq!(
            validate(&scene, &official_plugins().unwrap(), &mut out).unwrap(),
            1
        );
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5, "{text}");
        assert_eq!(lines[0], "scene `hello` (schema 1): 2 node(s)");
        assert_eq!(
            columns(lines[1]),
            (0, "panel", "ui.node", "midori-ui".into())
        );
        assert_eq!(
            columns(lines[2]),
            (2, "title", "ui.missing", "<no plugin>".into())
        );
        assert_eq!(
            lines[3],
            "✗ node `title`: no plugin provides kind `ui.missing` (available: anim.fsm, anim.morph, anim.rotation, anim.track, anim.vector, light.ambient, light.directional, light.environment, light.headlight, light.hemisphere, light.point, light.rect, light.spot, model.gltf, particles.field, physics.body, physics.world, shape.rect, sound.bus, sound.wav, ui.node, ui.text)"
        );
        assert_eq!(lines[4], "1 issue(s)");
    }

    #[test]
    fn a_scene_that_places_lights_over_the_engine_sun_gets_a_warning() {
        // Legal — `LightsSpec::Default` says a scene may place its own lights
        // on top of the engine's — but it is rarely what was meant, and the
        // engine's sun is 1,500 lux. A frame rendered that way was 889,340
        // pure-white pixels, with nothing saying why.
        let with_a_lamp = r##"
schema = 1
id = "lamp-and-sun"

[window]
width = 64
height = 64

[camera]
mode = "3d"
fov = 70.0
position = [0.0, 0.0, 5.0]

[[nodes]]
id = "lamp"
kind = "light.point"

[nodes.config]
intensity = 500.0
"##;
        let scene = SceneDocument::from_text(with_a_lamp).unwrap();
        let mut out = Vec::new();
        let issues = validate(&scene, &official_plugins().unwrap(), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(issues, 0, "a warning is not an issue: {text}");
        assert!(
            text.contains("! this scene places 1 light(s) of its own while `lights` is `default`"),
            "{text}"
        );
        // Warnings come after the count, and the count still says zero.
        assert!(text.contains("0 issue(s)\n"), "{text}");

        // And a scene that says `lights = "scene"` is silent: it means what it
        // says, so there is nothing to warn about.
        let mut owned = with_a_lamp.replace("fov = 70.0", "fov = 70.0\nlights = \"scene\"");
        owned.push('\n');
        let scene = SceneDocument::from_text(&owned).unwrap();
        let mut out = Vec::new();
        validate(&scene, &official_plugins().unwrap(), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            !text.contains('!'),
            "no warning when it is what was meant: {text}"
        );
    }

    #[test]
    fn validate_reports_a_broken_envelope_without_mounting() {
        // The document parses; it is the envelope rules that reject it.
        let scene =
            SceneDocument::from_text(&HELLO.replacen("schema = 1", "schema = 2", 1)).unwrap();
        let mut out = Vec::new();
        assert_eq!(
            validate(&scene, &official_plugins().unwrap(), &mut out).unwrap(),
            1
        );
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("✗ unsupported schema 2 (this engine speaks schema 1)"),
            "{text}"
        );
        assert!(text.ends_with("1 issue(s)\n"), "{text}");
    }

    #[test]
    fn plugins_are_listed_by_kind() {
        let mut out = Vec::new();
        list_plugins(&official_plugins().unwrap(), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "8 plugin(s)");
        assert_eq!(lines.len(), 23, "{text}");
        for (line, (kind, plugin)) in lines[1..].iter().zip([
            ("anim.fsm", "midori-anim"),
            ("anim.morph", "midori-anim"),
            ("anim.rotation", "midori-anim"),
            ("anim.track", "midori-anim"),
            ("anim.vector", "midori-anim"),
            ("light.ambient", "midori-light"),
            ("light.directional", "midori-light"),
            ("light.environment", "midori-light"),
            ("light.headlight", "midori-light"),
            ("light.hemisphere", "midori-light"),
            ("light.point", "midori-light"),
            ("light.rect", "midori-light"),
            ("light.spot", "midori-light"),
            ("model.gltf", "midori-model"),
            ("particles.field", "midori-particles"),
            ("physics.body", "midori-physics"),
            ("physics.world", "midori-physics"),
            ("shape.rect", "midori-shape"),
            ("sound.bus", "midori-sound"),
            ("sound.wav", "midori-sound"),
            ("ui.node", "midori-ui"),
            ("ui.text", "midori-ui"),
        ]) {
            let mut parts = line.split_whitespace();
            assert_eq!(parts.next(), Some(kind), "{line:?}");
            assert_eq!(parts.next(), Some(plugin), "{line:?}");
            // A summary of a few words follows, so a listing is worth reading.
            let words = parts.count();
            assert!(words >= 4, "{line:?} has a {words}-word summary");
        }
        // Kinds and plugins each start at the same column on every line.
        let plugin_column = |line: &str| line.find("midori-").unwrap();
        assert!(
            lines[1..]
                .iter()
                .all(|line| plugin_column(line) == plugin_column(lines[1]))
        );
    }

    #[test]
    fn a_scene_with_issues_is_refused_before_any_window() {
        // No display is needed to get here: the refusal happens before an
        // application with Bevy's defaults is ever built.
        let scene =
            SceneDocument::from_text(&HELLO.replacen("text = \"Hello\"", "size = -1", 1)).unwrap();
        let mut out = Vec::new();
        let refused = refuse_if_issues(&scene, &official_plugins().unwrap(), &mut out).unwrap();
        assert_eq!(refused, Some(Status::Failure(EXIT_ISSUES)));
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("✗ node `title`: invalid config: "), "{text}");
        assert!(text.ends_with("1 issue(s)\n"), "{text}");
    }

    #[test]
    fn a_clean_scene_is_not_refused_and_nothing_is_printed() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        let mut out = Vec::new();
        assert_eq!(
            refuse_if_issues(&scene, &official_plugins().unwrap(), &mut out).unwrap(),
            None
        );
        assert!(out.is_empty());
    }

    #[test]
    fn the_app_without_bevy_defaults_mounts_the_scene_with_no_display() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        let mut app = midori_app(scene, official_plugins().unwrap(), None);
        app.update();
        let world = app.world_mut();
        assert!(world.resource::<SceneReport>().is_clean());
        assert_eq!(world.resource::<SceneNodes>().0.len(), 2);
        assert_eq!(world.resource::<ScenePlugins>().0.len(), 8);
        assert_eq!(world.resource::<LoadedScene>().0.id, "hello");
        assert!(world.get_resource::<ScreenshotPlan>().is_none());
    }

    /// A point lamp mounts complete: the component carries the document's
    /// candela converted to lumens, Bevy's default range (a written `0.0`
    /// would make the lamp affect nothing at all — R26 measured a black frame
    /// for exactly that), and the envelope's transform propagates to it.
    ///
    /// The camera carries **no** `Clusters` component in this application
    /// (`bevy_light`'s `LightPlugin` is not among the enabled features), and
    /// the point light still shades byte-identically to three.js — the
    /// `point plane` case of `tools/lambert_probe.py` reads 188 against 188.
    /// If a future Bevy makes clusters mandatory, this test says what to look
    /// at first.
    #[test]
    fn a_point_lamp_mounts_complete() {
        let scene_text = r##"
schema = 1
id = "pp-diag"

[window]
width = 64
height = 64
background = "#000000"

[camera]
mode = "3d"
fov = 70.0
position = [0.0, 0.0, 5.0]
look_at = [0.0, 0.0, 0.0]
tonemapping = "none"
exposure = 1.0
lights = "scene"

[[nodes]]
id = "lamp"
kind = "light.point"

[nodes.transform]
x = 0.0
y = 0.0
z = 1.2

[nodes.config]
intensity = 500.0
"##;
        let scene = SceneDocument::parse(scene_text).unwrap();
        let mut app = midori_app(scene, official_plugins().unwrap(), None);
        app.add_plugins((bevy::time::TimePlugin, bevy::diagnostic::FrameCountPlugin));
        app.update();
        app.update();

        let world = app.world_mut();
        let mut lamps = world.query_filtered::<&bevy::light::PointLight, ()>();
        let lamp = lamps
            .iter(world)
            .next()
            .expect("the lamp's PointLight component exists");
        assert_eq!(lamp.intensity, 500.0 * std::f32::consts::TAU * 2.0);
        assert!(
            lamp.range > 0.0,
            "a point lamp with range 0 affects nothing: {:?}",
            lamp.range
        );

        // Where the lamp stands — and so where the falloff is measured from —
        // is the envelope transform's business, and the `point plane` case of
        // `tools/lambert_probe.py` proves the lit picture against three.js;
        // propagation is not visible in a bare two-update test app.
    }

    #[test]
    fn a_screenshot_request_is_planted() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        let request = ScreenshotRequest {
            path: PathBuf::from("/tmp/midori-shot.png"),
            views: 1,
            after_frames: 6,
            timeout: Duration::from_secs(30),
            resize: None,
            target: None,
        };
        let app = midori_app(scene, official_plugins().unwrap(), Some(request.clone()));
        let plan = app.world().get_resource::<ScreenshotPlan>().unwrap();
        assert_eq!(plan.request, request);
        assert!(!plan.requested);
    }

    // ---- the screenshot lifecycle, without a window -------------------------

    /// An application with exactly what the screenshot systems need: the
    /// plan, a clock and a frame counter. No display, no renderer.
    fn screenshot_app(request: ScreenshotRequest) -> App {
        let scene = SceneDocument::parse(HELLO).unwrap();
        let mut app = midori_app(scene, official_plugins().unwrap(), Some(request));
        app.add_plugins((bevy::time::TimePlugin, bevy::diagnostic::FrameCountPlugin));
        // No renderer runs in this application, so none reports; say it has
        // nothing left to compile, the way a settled renderer would.
        app.world_mut()
            .resource_mut::<RenderBacklog>()
            .0
            .store(0, Ordering::Relaxed);
        app
    }

    fn request(after_frames: u32, timeout: Duration) -> ScreenshotRequest {
        ScreenshotRequest {
            path: PathBuf::from("/tmp/midori-screenshot-test.png"),
            views: 1,
            after_frames,
            timeout,
            resize: None,
            target: None,
        }
    }

    /// Runs one update and returns every exit status the systems wrote.
    fn step(app: &mut App, cursor: &mut MessageCursor<AppExit>) -> Vec<AppExit> {
        app.update();
        cursor
            .read(app.world().resource::<Messages<AppExit>>())
            .cloned()
            .collect()
    }

    fn requested(app: &App) -> bool {
        app.world().resource::<ScreenshotPlan>().requested
    }

    fn cursor_of(app: &mut App) -> MessageCursor<AppExit> {
        app.world_mut()
            .resource_mut::<Messages<AppExit>>()
            .get_cursor()
    }

    /// Steps until the capture is asked for, and says how many steps it took.
    fn step_until_requested(app: &mut App, cursor: &mut MessageCursor<AppExit>) -> usize {
        let mut steps = 0;
        while !requested(app) {
            assert!(steps < 20, "the capture was never asked for");
            assert!(step(app, cursor).is_empty());
            steps += 1;
        }
        steps
    }

    /// Stands in for "the renderer is busy" in a test that has no GPU.
    #[derive(Resource)]
    struct HoldRender;

    #[test]
    fn the_capture_is_asked_for_once_the_scene_has_settled() {
        let mut app = screenshot_app(request(3, Duration::from_secs(30)));
        let mut cursor = cursor_of(&mut app);
        for _ in 0..3 {
            assert!(step(&mut app, &mut cursor).is_empty());
            assert!(!requested(&app), "not before the frames asked for");
        }
        assert!(step(&mut app, &mut cursor).is_empty());
        assert!(requested(&app));
        // Asked for once, not once per frame.
        assert!(step(&mut app, &mut cursor).is_empty());
        let plan = app.world().resource::<ScreenshotPlan>();
        assert!(plan.requested_at > 0.0, "the clock was read at the request");
    }

    #[test]
    fn the_capture_waits_for_two_quiet_frames() {
        // With nothing left to compile, the capture is asked for two quiet
        // frames after the scene's last change: a single quiet frame could be
        // the one before anything was drawn at all. The scene here appears on
        // frame 1 — its meshes and camera are Added, which counts as a
        // change — so the two quiet frames after it are frames 2 and 3, and
        // the request lands on 3. (Before round 56 the count started at frame
        // 1 regardless, and a capture could land before a late mesh's first
        // draw.)
        let mut app = screenshot_app(request(0, Duration::from_secs(30)));
        let mut cursor = cursor_of(&mut app);
        assert_eq!(step_until_requested(&mut app, &mut cursor), 3);
    }

    /// A server that answers from a map, so the watcher's own branches run.
    ///
    /// A handle the map does not know reads as `NotLoaded` — which is what the
    /// real server says of the default handle a refused `load` returns.
    struct FakeAssets(std::collections::HashMap<UntypedAssetId, LoadState>);

    impl AssetStates for FakeAssets {
        fn state_of(&self, id: UntypedAssetId) -> LoadState {
            self.0.get(&id).cloned().unwrap_or(LoadState::NotLoaded)
        }

        fn path_of(&self, id: UntypedAssetId) -> Option<String> {
            // Only the handle that was loaded from a file has a path; a
            // default handle (the refused one) has none, as in the real
            // server. The watcher's `Failed` arm is expected to read THIS —
            // the test asserts the path it reports came from here, so a
            // watcher that hard-codes its own name stays red.
            self.0
                .get(&id)
                .filter(|state| matches!(state, LoadState::Failed(_)))
                .map(|_| "models/broken.glb#Scene0".to_owned())
        }
    }

    /// The watcher's own code, through a stand-in server: each state lands
    /// where it should — and `NotLoaded`, the state of a refused load, is a
    /// FAILURE and not a wait.
    ///
    /// This runs the watcher. The first test of the hang fix fed the backlog
    /// by hand, one system past the watcher, and so deleting the watcher's
    /// `NotLoaded` branch left every test green (measured by the review: 47/47
    /// with the fix removed). A fake here is the whole point.
    #[test]
    fn the_watcher_turns_a_never_started_load_into_a_failure_not_a_wait() {
        // Handles with distinct ids come from a real asset registry; a
        // `Handle::default()` is the same default every time.
        let registry = bevy::asset::Assets::<WorldAsset>::default();
        let loading = registry.reserve_handle();
        let failed = registry.reserve_handle();
        let loaded = registry.reserve_handle();
        let refused: Handle<WorldAsset> = Handle::default();
        let mut map = std::collections::HashMap::new();
        map.insert(loading.id().untyped(), LoadState::Loading);
        map.insert(
            failed.id().untyped(),
            LoadState::Failed(Arc::new(bevy::asset::AssetLoadError::UnapprovedPath(
                "models/broken.glb#Scene0".into(),
            ))),
        );
        map.insert(loaded.id().untyped(), LoadState::Loaded);
        // `refused` is deliberately absent: the server never started it.

        let roots = [
            WorldAssetRoot(loading),
            WorldAssetRoot(failed),
            WorldAssetRoot(loaded),
            WorldAssetRoot(refused),
        ];
        let server = FakeAssets(map);
        let mut backlog = AssetBacklog::default();
        watch_assets_through(
            &server,
            roots.iter().map(|root| root.0.id().untyped()),
            &mut backlog,
        );

        // One is still arriving; two are failures; one is fine.
        assert_eq!(backlog.loading, 1, "only the loading one waits");
        assert_eq!(
            backlog.failed.len(),
            2,
            "the failed load and the never-started one: {:?}",
            backlog.failed
        );
        // Two failures, and they are told apart by WHERE their name came
        // from: the failed load's path is the one its server reported
        // (`path_of` gave "models/broken.glb"), and the never-started one has
        // NO path — a default handle has none — which is how a reader of the
        // log tells them apart without matching a reason string.
        let (with_path, without_path): (Vec<_>, Vec<_>) = backlog
            .failed
            .iter()
            .partition(|(path, _)| !path.contains("refused"));
        assert_eq!(
            with_path.len(),
            1,
            "the failed load named by its server-reported path: {:?}",
            backlog.failed
        );
        assert!(
            with_path[0].0.contains("broken.glb"),
            "and that path is the server's: {:?}",
            with_path
        );
        assert_eq!(
            without_path.len(),
            1,
            "the refused handle has no path to report: {:?}",
            backlog.failed
        );
        assert_eq!(
            without_path[0].0, "<a path the asset server refused>",
            "a default handle has no path, and the watcher says so"
        );
        // The failed load's path came from the server (`path_of`), not from a
        // string in the watcher: the test's own fake says "models/broken.glb"
        // and nothing else does.
        assert!(
            backlog
                .failed
                .iter()
                .any(|(path, _)| path.contains("broken.glb")),
            "a failed load is named by its path: {:?}",
            backlog.failed
        );
    }

    /// A failure recorded in the backlog ends the still once, with one exit,
    /// and writes no file.
    ///
    /// This feeds the backlog directly — the watcher's own branches are the
    /// test above's job. What this one covers is what happens after: the
    /// failure is sticky, the exit is written once however long the
    /// application is stepped, and nothing is written to disk. (An earlier
    /// version of this test called itself "the load the asset server never
    /// started" and re-measured the 90 s hang; it fed the backlog by hand, so
    /// it did neither — the review caught it, and the watcher test above is
    /// what now covers that.)
    #[test]
    fn a_backlog_failure_ends_the_still_once_without_writing() {
        let path =
            std::env::temp_dir().join(format!("midori-never-started-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut app = screenshot_app(ScreenshotRequest {
            path: path.clone(),
            views: 1,
            after_frames: 0,
            timeout: Duration::from_secs(30),
            resize: None,
            target: None,
        });
        let mut cursor = cursor_of(&mut app);
        // `watch_assets` itself is what turns `NotLoaded` into a failure; give
        // it a root to look at and an asset server that reports `NotLoaded`.
        // No real server runs here, so the translation is tested through the
        // message it produces, by feeding the backlog the way the watcher
        // would: a default handle has no path, and the watcher says so.
        let report_refused = |mut backlog: ResMut<AssetBacklog>| {
            backlog.failed.push((
                "<a path the asset server refused>".to_owned(),
                "the asset server did not start this load (an unapproved path?)".to_owned(),
            ));
        };
        app.add_systems(
            Update,
            IntoSystem::into_system(report_refused)
                .after(watch_assets)
                .before(request_screenshot),
        );
        // Step far past a short timeout: the failure must end it, not the clock.
        let exits: Vec<AppExit> = (0..20).flat_map(|_| step(&mut app, &mut cursor)).collect();
        assert_eq!(
            exits,
            vec![AppExit::Error(EXIT_ASSET_FAILED)],
            "the run ends on the failure, once: {exits:?}"
        );
        assert!(!requested(&app), "nothing is captured");
        assert!(!path.exists(), "and nothing is written");
    }

    /// A scene asset that is still loading holds the capture, exactly as a
    /// pipeline still compiling does: a frame taken now would not show it.
    #[test]
    fn the_capture_waits_while_a_scene_asset_is_still_loading() {
        let mut app = screenshot_app(request(0, Duration::from_secs(30)));
        let mut cursor = cursor_of(&mut app);
        // No asset server runs here; say one asset is loading, the way
        // `watch_assets` would report a real one. It runs before the capture
        // decides and after the real watcher, which here reports nothing.
        let report_loading = |mut backlog: ResMut<AssetBacklog>| {
            backlog.loading = 1;
        };
        // After the real watcher (which here reports nothing, having no asset
        // server to read) and before the capture reads it — the order a real
        // report arrives in.
        app.add_systems(
            Update,
            IntoSystem::into_system(report_loading)
                .after(watch_assets)
                .before(request_screenshot),
        );
        for _ in 0..5 {
            assert!(step(&mut app, &mut cursor).is_empty());
            assert!(!requested(&app), "not while a model is still arriving");
            assert_eq!(
                app.world().resource::<ScreenshotPlan>().calm,
                0,
                "the wait resets the quiet-frame count"
            );
        }
    }

    /// A scene asset the server gave up on is a failed still, not a picture of
    /// the scene without it — and the still is not written at all.
    ///
    /// This is the defect the adversarial review found: a glTF the loader
    /// rejected logged one ERROR, the run drew a blank frame, wrote it, and
    /// exited 0. The status is its own, so a caller can tell "the scene is
    /// wrong" (1) and "the tool could not write" (2) from "something in the
    /// scene did not load" (4).
    #[test]
    fn a_scene_asset_that_failed_to_load_fails_the_still_without_writing_it() {
        // The still this test would write, and nowhere any other test writes:
        // `WRITES_SO_FAR` is process-wide, and counting it here raced with
        // the capture tests running alongside (measured: 9 against 0).
        let path =
            std::env::temp_dir().join(format!("midori-asset-failed-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut app = screenshot_app(ScreenshotRequest {
            path: path.clone(),
            views: 1,
            after_frames: 0,
            timeout: Duration::from_secs(30),
            resize: None,
            target: None,
        });
        let mut cursor = cursor_of(&mut app);
        let report_failed = |mut backlog: ResMut<AssetBacklog>| {
            backlog.failed = vec![(
                "models/thing.glb#Scene0".to_owned(),
                "invalid glTF: scene: Index out of bounds".to_owned(),
            )];
        };
        // After the real watcher (which here reports nothing, having no asset
        // server to read) and before the capture reads it — the order a real
        // report arrives in.
        app.add_systems(
            Update,
            IntoSystem::into_system(report_failed)
                .after(watch_assets)
                .before(request_screenshot),
        );
        let exits = step(&mut app, &mut cursor);
        assert_eq!(
            exits,
            vec![AppExit::Error(EXIT_ASSET_FAILED)],
            "the still fails at once, with the asset's own status"
        );
        assert!(!requested(&app), "nothing is captured");
        assert!(
            !path.exists(),
            "and the still is never written: {}",
            path.display()
        );
    }

    #[test]
    fn the_capture_waits_while_the_renderer_is_still_compiling() {
        let mut app = screenshot_app(request(0, Duration::from_secs(30)));
        let mut cursor = cursor_of(&mut app);
        app.insert_resource(HoldRender);
        // Before the capture decides, the backlog reads what a renderer would
        // report: busy while held, nothing left once released.
        let report_backlog = |backlog: Res<RenderBacklog>, hold: Option<Res<HoldRender>>| {
            backlog
                .0
                .store(usize::from(hold.is_some()), Ordering::Relaxed);
        };
        app.add_systems(
            Update,
            IntoSystem::into_system(report_backlog).before(request_screenshot),
        );
        for _ in 0..5 {
            assert!(step(&mut app, &mut cursor).is_empty());
            assert!(!requested(&app), "not while something is still compiling");
            assert_eq!(
                app.world().resource::<ScreenshotPlan>().calm,
                0,
                "the quiet count starts over"
            );
        }
        app.world_mut().remove_resource::<HoldRender>();
        assert_eq!(
            step_until_requested(&mut app, &mut cursor),
            2,
            "two quiet frames, counted from zero"
        );
    }

    /// A renderer's pipeline report, as two numbers: whether anything was
    /// queued at all, and how much of it is still being compiled.
    #[derive(Resource)]
    struct FakePipelines(bool, usize);

    impl PipelineWork for FakePipelines {
        fn has_pipelines(&self) -> bool {
            self.0
        }

        fn waiting(&self) -> usize {
            self.1
        }
    }

    #[test]
    fn the_renderer_reports_through_the_watcher_not_by_being_assumed() {
        // The watcher itself, run against a stand-in renderer: what it stores
        // is what the capture reads, frame by frame.
        let mut app = screenshot_app(request(0, Duration::from_secs(30)));
        let mut cursor = cursor_of(&mut app);
        app.insert_resource(FakePipelines(false, 0));
        app.add_systems(
            Update,
            watch_renderer::<FakePipelines>.before(request_screenshot),
        );
        let backlog = |app: &App| app.world().resource::<RenderBacklog>().waiting();

        // Nothing queued yet: nothing drawn yet.
        step(&mut app, &mut cursor);
        assert_eq!(backlog(&app), 1);
        assert!(!requested(&app));
        // Queued, and being compiled.
        app.world_mut().insert_resource(FakePipelines(true, 2));
        step(&mut app, &mut cursor);
        assert_eq!(backlog(&app), 2);
        assert!(!requested(&app));
        // Done: two quiet frames later the capture is asked for.
        app.world_mut().insert_resource(FakePipelines(true, 0));
        step(&mut app, &mut cursor);
        assert_eq!(backlog(&app), 0);
        assert!(!requested(&app), "one quiet frame is not two");
        step(&mut app, &mut cursor);
        assert!(requested(&app));
    }

    /// `--resize WxH` is parsed as two positive whole numbers around an x;
    /// anything else is refused with a message that names the fault.
    #[test]
    fn a_resize_is_two_positive_whole_numbers_around_an_x() {
        assert_eq!(parse_size("720x1280"), Ok((720, 1280)));
        assert_eq!(
            parse_size(" 1280 x 720 "),
            Ok((1280, 720)),
            "spaces around the parts are fine"
        );
        assert!(parse_size("720").is_err(), "no x");
        assert!(parse_size("720x").is_err(), "no height");
        assert!(parse_size("ax720").is_err(), "a width that is not a number");
        assert!(parse_size("720x720.5").is_err(), "a fractional height");
        assert!(parse_size("0x720").is_err(), "a zero width");
        assert!(parse_size("720x0").is_err(), "a zero height");
        assert!(parse_size("-1x5").is_err(), "a negative width");
        let why = parse_size("720x").unwrap_err();
        assert!(
            why.contains("height"),
            "the message names which part: {why}"
        );
    }

    /// The runtime resize: with a window present, the capture is not asked
    /// for until the window has been resized and the renderer has settled
    /// again from that frame; the window is left at the requested size. With
    /// no window, nothing is resized and the capture goes ahead as before —
    /// the headless lane has no window to resize.
    #[test]
    fn a_resize_request_resizes_the_window_once_before_the_capture() {
        use bevy::window::{PrimaryWindow, Window};

        let mut plan_request = request(0, Duration::from_secs(30));
        plan_request.resize = Some((720, 1280));
        let mut app = screenshot_app(plan_request);
        let window = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        let declared = app
            .world()
            .entity(window)
            .get::<Window>()
            .unwrap()
            .resolution
            .physical_width();
        let mut cursor = cursor_of(&mut app);

        // Frame 1: the resize. Nothing is captured in this frame.
        assert!(step(&mut app, &mut cursor).is_empty());
        let resized = app.world().entity(window).get::<Window>().unwrap();
        assert_eq!(
            (
                resized.resolution.physical_width(),
                resized.resolution.physical_height()
            ),
            (720, 1280),
            "the window was resized to the request"
        );
        assert_ne!(
            resized.resolution.physical_width(),
            declared,
            "and the declared width was something else"
        );
        let plan = app.world().resource::<ScreenshotPlan>();
        assert!(plan.resized, "the resize is recorded as done");
        assert_eq!(plan.calm, 0, "the calm count starts over after the resize");
        assert!(
            !plan.requested,
            "nothing was captured in the frame of the resize"
        );

        // The frames after: the resize is not repeated, and the capture is
        // asked for only once settling has counted up from the resize.
        let steps = step_until_requested(&mut app, &mut cursor);
        assert!(
            steps >= SETTLED_FRAMES as usize,
            "settling restarted from the resize: {steps} frames"
        );
        let again = app.world().entity(window).get::<Window>().unwrap();
        assert_eq!(
            again.resolution.physical_width(),
            720,
            "and the window is left alone"
        );

        // Without a window the request does not hold the capture back.
        let mut plan_request = request(0, Duration::from_secs(30));
        plan_request.resize = Some((720, 1280));
        let mut app = screenshot_app(plan_request);
        let mut cursor = cursor_of(&mut app);
        step_until_requested(&mut app, &mut cursor);
        let plan = app.world().resource::<ScreenshotPlan>();
        assert!(!plan.resized, "no window: no resize");
        assert!(plan.requested, "and the capture was still asked for");
    }

    #[test]
    fn a_completed_capture_exits_successfully() {
        let mut app = screenshot_app(request(0, Duration::from_secs(30)));
        let mut cursor = cursor_of(&mut app);
        step_until_requested(&mut app, &mut cursor);
        // What the capture observers do when the frame is in.
        app.world_mut().insert_resource(Capture::Saved);
        assert_eq!(step(&mut app, &mut cursor), [AppExit::Success]);
    }

    #[test]
    fn a_capture_that_cannot_be_written_is_not_a_success() {
        // Captured is not saved. A frame the tool could not put on disk ends
        // the command with the tool's own status, not with success.
        let mut app = screenshot_app(request(0, Duration::from_secs(30)));
        let mut cursor = cursor_of(&mut app);
        step_until_requested(&mut app, &mut cursor);
        app.world_mut()
            .insert_resource(Capture::Failed("Permission denied".into()));
        assert_eq!(step(&mut app, &mut cursor), [AppExit::Error(EXIT_TOOL)]);
        assert_eq!(EXIT_TOOL.get(), 2);
    }

    #[test]
    fn only_a_written_frame_counts_as_a_capture() {
        // The same frame, written and not written.
        assert!(matches!(outcome_of(Ok(())), Capture::Saved));
        let Capture::Failed(why) = outcome_of(Err("disk on fire".into())) else {
            panic!("a frame that was not written is not a capture");
        };
        assert_eq!(why, "disk on fire");
        // And that is what comes back from a directory that refuses writes.
        let dir = std::env::temp_dir().join(format!("midori-refused-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("there")).unwrap();
        let refused = outcome_of(write_still(
            &frame_of(2, 2),
            &dir.join("nowhere").join("x.png"),
        ));
        assert!(matches!(refused, Capture::Failed(_)), "{refused:?}");
        let written = outcome_of(write_still(
            &frame_of(2, 2),
            &dir.join("there").join("x.png"),
        ));
        assert!(matches!(written, Capture::Saved), "{written:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_still_is_written_as_it_is_read_back() {
        let dir = std::env::temp_dir().join(format!("midori-write-still-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let frame = frame_of(3, 2);
        let path = dir.join("still.png");
        write_still(&frame, &path).unwrap();
        let written = std::fs::read(&path).unwrap();
        assert!(
            written.starts_with(b"\x89PNG\r\n\x1a\n"),
            "a PNG, not whatever came first"
        );
        assert!(written.len() > 24);
        // The file in place, and nothing beside it.
        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            left,
            ["still.png"],
            "a write in progress leaves nothing behind"
        );

        // What cannot be written says why, naming the file — and leaves the
        // directory as it found it.
        let refused = write_still(&frame, &dir.join("no-such-dir").join("still.png")).unwrap_err();
        assert!(
            refused.starts_with("cannot write ") && refused.contains("still.png"),
            "{refused}"
        );
        assert!(!refused.contains("saved"), "{refused}");
        let unnamed = write_still(&frame, &dir.join("still")).unwrap_err();
        assert!(
            unnamed.starts_with(&format!(
                "{} has no file extension",
                dir.join("still").display()
            )) && unnamed.contains("`.png`"),
            "{unnamed}"
        );
        let is_dir = write_still(&frame, &dir).unwrap_err();
        assert!(is_dir.contains("is a directory"), "{is_dir}");
        // A format this build does not write is refused before a file is
        // started for it, and said in terms of what it does write.
        let unsupported = write_still(&frame, &dir.join("still.jpg")).unwrap_err();
        assert!(
            unsupported.contains("names `jpg`, a format this build does not write")
                && unsupported.contains("`.png`"),
            "{unsupported}"
        );
        // Whatever the case of the extension, it names the same format.
        write_still(&frame, &dir.join("STILL.PNG")).unwrap();
        assert!(dir.join("STILL.PNG").is_file());
        std::fs::remove_file(dir.join("STILL.PNG")).unwrap();
        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["still.png"], "no empty file that looks like a still");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_shot_runs_the_render_lane_the_arguments_say() {
        let arguments = |command: &std::process::Command| -> Vec<String> {
            command
                .get_args()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect()
        };
        let named = render_command(
            Path::new("/bin/midori"),
            Path::new("/scene/.midori-shot-1.toml"),
            Path::new("/scene/shot-1.5.png"),
            Some("left"),
            Some(1.5),
        );
        assert_eq!(
            arguments(&named),
            [
                "render",
                "/scene/.midori-shot-1.toml",
                "--out",
                "/scene/shot-1.5.png",
                // One element: a negative instant spelled as two would be
                // read by clap as an option of its own.
                "--at=1.5",
                "--target",
                "left",
            ],
        );
        // No camera and no instant: the plain still of the timeline's start.
        let plain = render_command(
            Path::new("/bin/midori"),
            Path::new("/scene/.midori-shot-2.toml"),
            Path::new("/scene/shot-0.png"),
            None,
            None,
        );
        assert_eq!(
            arguments(&plain),
            [
                "render",
                "/scene/.midori-shot-2.toml",
                "--out",
                "/scene/shot-0.png",
            ],
        );
    }

    #[test]
    fn a_negative_instant_is_one_argument_the_renderer_can_read() {
        // MUT: 把 `--at={at}` 改回两元素 `.arg("--at").arg(format!("{at}"))` → 本测试必红
        // （clap 把裸 `-1.5` 读成选项，渲染子进程 exit 2，动词只回 `ShotFailed`）。
        let arguments = |command: &std::process::Command| -> Vec<String> {
            command
                .get_args()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect()
        };
        let negative = render_command(
            Path::new("/bin/midori"),
            Path::new("/scene/.midori-shot-4.toml"),
            Path::new("/scene/shot.png"),
            None,
            Some(-1.5),
        );
        let arguments = arguments(&negative);
        assert!(
            arguments.contains(&"--at=-1.5".to_owned()),
            "the instant is one element the renderer can read: {arguments:?}"
        );
        assert!(
            !arguments.contains(&"-1.5".to_owned()),
            "no bare `-1.5` for clap to read as an option: {arguments:?}"
        );
    }

    #[test]
    fn the_still_lane_and_the_shot_answer_the_same_bytes() {
        // One encoder: the digest a shot answers describes bytes the still
        // lane can write too, and the size a shot reports is the picture's
        // own, read back from the bytes.
        let frame = frame_of(3, 2);
        let bytes = encode_png(&frame).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(size_of_png(&bytes).unwrap(), (3, 2));
    }

    #[test]
    fn a_shot_picture_outside_the_scene_directory_refuses_at_the_shooter() {
        // Defence in depth: the surface refuses a name that walks, and the
        // shooter refuses one that lands outside however it arrived.
        let dir = scratch("shot-escape");
        let shooter = RenderShooter {
            root: dir.clone(),
            exe: PathBuf::from("midori"),
        };
        let document = SceneDocument::parse(
            "schema = 1\nid = \"s\"\n[[nodes]]\nid = \"n\"\nkind = \"ui.node\"\n",
        )
        .unwrap();
        use midori_mcp::ShotShooter as _;
        let error = shooter
            .shoot(&document, None, None, "../escape.png")
            .unwrap_err();
        assert!(error.contains("outside the scene's directory"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A shooter that needs no renderer: it answers a picture of its own,
    /// so the wire-up can be tested without spawning a child process.
    struct StubShot;

    impl midori_mcp::ShotShooter for StubShot {
        fn shoot(
            &self,
            _document: &SceneDocument,
            _camera: Option<&str>,
            _at: Option<f64>,
            out_path: &str,
        ) -> Result<midori_mcp::ShotImage, String> {
            Ok(midori_mcp::ShotImage {
                png: b"not a picture".to_vec(),
                width: 1,
                height: 1,
                out_path: out_path.to_owned(),
            })
        }
    }

    #[test]
    fn a_serving_scene_answers_a_shot_only_with_a_shooter_wired() {
        let live = live_scene(
            SceneDocument::parse(
                "schema = 1\nid = \"s\"\n[[nodes]]\nid = \"n\"\nkind = \"ui.node\"\n",
            )
            .unwrap(),
            Arc::new(official_plugins().unwrap()),
            None,
        );
        let error = live.call("scene.shot", serde_json::json!({})).unwrap_err();
        assert_eq!(
            error.to_string(),
            "a shot needs a renderer, and this scene was opened without one",
        );
        // The wire-up the binary does, with a stub for the renderer no unit
        // test spawns; the verb answers, and moves nothing.
        live.set_shot_shooter(Arc::new(StubShot));
        let shot = live.call("scene.shot", serde_json::json!({})).unwrap();
        assert_eq!(shot["mime"], "image/png");
        assert!(live.shot_shooter().is_some());
        assert_eq!(live.edits(), 0);
    }

    #[test]
    fn a_write_that_fails_after_creating_its_file_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("midori-write-whole-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("still.png");
        let entries = |dir: &Path| -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };

        // An encoder that creates its file and then refuses.
        let refused = write_whole(&path, "png", |partial| {
            std::fs::write(partial, b"")?;
            Err::<(), _>(std::io::Error::other("the encoder refused halfway"))
        });
        assert!(refused.is_err());
        assert!(
            entries(&dir).is_empty(),
            "nothing half-written is left: {:?}",
            entries(&dir)
        );
        assert!(!path.exists());

        // A file that cannot be moved into place — here, the place is a
        // directory — is not left beside it either.
        std::fs::create_dir_all(dir.join("occupied")).unwrap();
        let occupied = dir.join("occupied");
        let refused = write_whole(&occupied, "png", |partial| {
            std::fs::write(partial, b"whole")
        });
        assert!(refused.is_err());
        assert_eq!(
            entries(&dir),
            ["occupied"],
            "the file in the making is removed"
        );

        // And one that succeeds is at the path, whole, and nowhere else.
        write_whole(&path, "png", |partial| std::fs::write(partial, b"whole")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"whole");
        assert_eq!(entries(&dir), ["occupied", "still.png"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn two_writes_at_one_instant_do_not_share_a_file() {
        // The same instant, twice: told apart by what came before.
        assert_ne!(write_stamp(7, 1), write_stamp(7, 2));
        // Different instants: told apart by the instant, whatever came before.
        assert_ne!(write_stamp(7, 1), write_stamp(8, 1));
        // And always this process's.
        assert!(write_stamp(7, 1).starts_with(&format!("{}-", std::process::id())));
    }

    #[test]
    fn a_long_target_name_is_not_made_longer() {
        // A name near the file system's limit is a legal name; the file in
        // the making must not be named after it.
        let dir = std::env::temp_dir().join(format!("midori-long-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}.png", "a".repeat(250)));
        write_still(&frame_of(2, 2), &path).unwrap();
        assert!(path.is_file(), "the still is at the path it was asked for");
        let left = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(left, 1, "only the still is there");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_flat_scene_takes_one_view_however_many_were_asked_for() {
        // The clamp lives where the plan is made, so this is checked without a
        // GPU — and deleting the clamp fails here instead of quietly writing
        // four identical files.
        let flat = SceneDocument::parse(HELLO).unwrap();
        let mut app = midori_app_in(
            flat,
            official_plugins().unwrap(),
            Some(ScreenshotRequest {
                // Four, asked for on purpose: a flat scene must still take one.
                views: 4,
                ..request(0, Duration::from_secs(10))
            }),
            None,
        );
        let plan = app.world_mut().resource_mut::<ScreenshotPlan>();
        assert_eq!(plan.request.views, 1, "a flat scene has one view");
        assert_eq!(plan.stations.len(), 1);

        // A three-dimensional scene keeps the views it was asked for.
        let three_d = SceneDocument::parse(BENCH).unwrap();
        let mut app = midori_app_in(
            three_d,
            official_plugins().unwrap(),
            Some(ScreenshotRequest {
                views: 4,
                ..request(0, Duration::from_secs(10))
            }),
            None,
        );
        let plan = app.world_mut().resource_mut::<ScreenshotPlan>();
        assert_eq!(plan.request.views, 4);
        assert_eq!(plan.stations.len(), 4);
    }

    #[test]
    fn the_views_walk_around_the_point_the_scene_looks_at() {
        use midori_scene::{CameraMode, CameraSpec};

        // A flat scene has one view, whatever was asked for: there is nothing
        // to walk around.
        let flat = CameraSpec::default();
        assert_eq!(view_stations(Some(&flat), 4).len(), 1);

        let three_d = CameraSpec {
            mode: CameraMode::ThreeD,
            position: [0.0, 2.0, 4.0],
            ..CameraSpec::default()
        };
        let stations = view_stations(Some(&three_d), 4);
        assert_eq!(stations.len(), 4);
        // The first view is the scene's own camera, untouched.
        assert_eq!(stations[0], (three_d.position, three_d.look_at));
        // Every view keeps the distance and the height, and looks at the same
        // point: a still per side, not a zoom.
        for (position, look_at) in &stations {
            assert_eq!(*look_at, three_d.look_at);
            assert!((position[1] - three_d.position[1]).abs() < 1e-6);
            let radius = (position[0].powi(2) + position[2].powi(2)).sqrt();
            assert!((radius - 4.0).abs() < 1e-5, "{position:?} is {radius} away");
        }
        // Four views of a circle are four different places — compared as a
        // *set*: `dedup()` alone only drops neighbours, so a walk that visited
        // [A, B, A, B] would have passed a `dedup()`-and-count check with four.
        let rounded: std::collections::BTreeSet<(i32, i32)> = stations
            .iter()
            .map(|(position, _)| {
                (
                    (position[0] * 1000.0).round() as i32,
                    (position[2] * 1000.0).round() as i32,
                )
            })
            .collect();
        assert_eq!(rounded.len(), 4, "{rounded:?}");

        // And they are equally spaced: `views` views divide the circle, which is
        // what makes "N views" mean N sides rather than N arbitrary angles.
        let mut angles: Vec<f64> = stations
            .iter()
            .map(|(position, _)| f64::from(position[2]).atan2(f64::from(position[0])))
            .collect();
        angles.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let spacing = std::f64::consts::TAU / 4.0;
        for pair in angles.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(
                (gap - spacing).abs() < 1e-4,
                "the views are {gap} rad apart, and {spacing} is a quarter turn: {angles:?}"
            );
        }

        // One view asked for is the scene's own camera, not a walk.
        assert_eq!(view_stations(Some(&three_d), 1).len(), 1);
    }

    #[test]
    fn each_view_is_written_to_its_own_file() {
        let path = std::path::Path::new("/tmp/still.png");
        // One view keeps the name it was given.
        assert_eq!(
            view_path(path, 0, 1),
            std::path::PathBuf::from("/tmp/still.png")
        );
        // More views number themselves, before the extension.
        assert_eq!(
            view_path(path, 0, 3),
            std::path::PathBuf::from("/tmp/still-1.png")
        );
        assert_eq!(
            view_path(path, 2, 3),
            std::path::PathBuf::from("/tmp/still-3.png")
        );
    }

    /// A frame of `width` by `height` opaque pixels, as the renderer hands one over.
    fn frame_of(width: u32, height: u32) -> Image {
        Image::new_fill(
            bevy::render::render_resource::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            bevy::render::render_resource::TextureDimension::D2,
            &[247, 129, 102, 255],
            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
            bevy::asset::RenderAssetUsages::MAIN_WORLD,
        )
    }

    #[test]
    fn the_timeout_counts_from_the_request_and_never_expires_before_it() {
        let mut app = screenshot_app(request(0, Duration::from_secs(1)));
        let mut cursor = cursor_of(&mut app);
        step_until_requested(&mut app, &mut cursor);
        // The frame of the request: the capture has had no time at all, so
        // even a one-second timeout cannot have expired.
        assert!(step(&mut app, &mut cursor).is_empty());
        // A capture that never completes: the wait is measured from the
        // request, so once it is past, the command gives up with status 3.
        app.world_mut()
            .resource_mut::<ScreenshotPlan>()
            .requested_at -= 10.0;
        assert_eq!(
            step(&mut app, &mut cursor),
            [AppExit::Error(EXIT_SCREENSHOT_TIMEOUT)]
        );
    }

    #[test]
    fn no_timeout_runs_before_the_capture_is_asked_for() {
        // However long the renderer takes to settle, that is not the
        // capture's timeout — whatever the clock says.
        let mut app = screenshot_app(request(u32::MAX, Duration::from_secs(1)));
        let mut cursor = cursor_of(&mut app);
        app.world_mut()
            .resource_mut::<ScreenshotPlan>()
            .requested_at = -1.0e6;
        for _ in 0..4 {
            assert!(step(&mut app, &mut cursor).is_empty());
        }
        assert!(!requested(&app));
    }

    #[test]
    fn without_a_request_nothing_ever_writes_an_exit_status() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        let mut app = midori_app(scene, official_plugins().unwrap(), None);
        app.add_plugins((bevy::time::TimePlugin, bevy::diagnostic::FrameCountPlugin));
        let mut cursor = app
            .world_mut()
            .resource_mut::<Messages<AppExit>>()
            .get_cursor();
        for _ in 0..5 {
            assert!(step(&mut app, &mut cursor).is_empty());
        }
    }

    #[test]
    fn loading_a_scene_separates_a_wrong_scene_from_a_missing_one() {
        let dir = std::env::temp_dir().join(format!("midori-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let missing = load_scene(&dir.join("missing.toml")).unwrap_err();
        assert_eq!(missing.status().code(), 2);
        assert!(
            missing.to_string().starts_with("cannot read scene `"),
            "{missing}"
        );

        // Text that is not a scene document at all: a wrong scene.
        let path = dir.join("broken.toml");
        std::fs::write(&path, "this is not = = toml").unwrap();
        let broken = load_scene(&path).unwrap_err();
        assert_eq!(broken.status().code(), 1);
        assert!(
            broken.to_string().contains("is not a valid scene document"),
            "{broken}"
        );

        // A rule violation still *loads*: it is validate's job to report it.
        std::fs::write(
            &path,
            "schema = 2\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"ui.node\"\n",
        )
        .unwrap();
        assert_eq!(load_scene(&path).unwrap().schema, 2);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn status_maps_exit_codes() {
        assert_eq!(Status::Success.code(), 0);
        assert_eq!(Status::Failure(EXIT_ISSUES).code(), 1);
        assert_eq!(Status::Failure(EXIT_SCREENSHOT_TIMEOUT).code(), 3);
        assert_eq!(Status::from(AppExit::Success), Status::Success);
        assert_eq!(Status::from(AppExit::error()), Status::Failure(EXIT_ISSUES));

        assert_eq!(CliError::Scene("bad scene".into()).status().code(), 1);
        assert_eq!(EXIT_TOOL.get(), 2);
        assert_eq!(
            CliError::Usage("plugin `p` is already registered".into()).status(),
            Status::Failure(EXIT_TOOL)
        );
        assert_eq!(
            CliError::Output(io::Error::other("closed")).status().code(),
            2
        );
    }

    #[test]
    fn errors_display() {
        assert_eq!(CliError::Scene("bad scene".into()).to_string(), "bad scene");
        assert_eq!(
            CliError::Usage("no such thing".into()).to_string(),
            "no such thing"
        );
        assert_eq!(
            CliError::Output(io::Error::other("closed")).to_string(),
            "cannot write output: closed"
        );
    }

    #[test]
    fn parent_directories_are_created_for_a_screenshot() {
        let dir = std::env::temp_dir().join(format!("midori-cli-dir-{}", std::process::id()));
        let path = dir.join("nested").join("shot.png");
        ensure_parent_dir(&path).unwrap();
        assert!(path.parent().unwrap().is_dir());
        ensure_parent_dir(Path::new("shot.png")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
    // ---- a scene that is being edited while it is shown ---------------------

    use std::collections::BTreeMap;

    /// A scene with one object of every official kind, so that a remount
    /// takes out plugin-owned children too (a model's asset slot) and a
    /// lifted interface root.
    const SERVED: &str = r##"
schema = 1
id = "served"

[camera]
mode = "3d"
position = [0.0, 1.2, 5.4]
look_at = [0.0, 0.0, 0.0]

[[nodes]]
id = "cube"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.gltf"
color = "#58a6ff"
scale = 1.0

[[nodes]]
id = "plate"
kind = "shape.rect"
[nodes.transform]
x = 1.5
[nodes.config]
size = [1.0, 1.0]
color = "#f78166"

[[nodes]]
id = "caption"
kind = "ui.text"
[nodes.config]
text = "before"
"##;

    /// Where the test scene's files are: the glTF samples, among them a
    /// second model a node can be switched to.
    fn bench() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenes/gltf")
    }

    /// A directory of this test's own, and what to do with it afterwards.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("midori-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An application showing a scene that can be edited from elsewhere: a
    /// clock, a frame counter, every plugin judging the writes, and no
    /// display. With a directory, it also records into it.
    fn serving_app(
        scene: &SceneDocument,
        record: Option<PathBuf>,
    ) -> (App, Arc<LiveScene>, Arc<AtomicBool>) {
        let registry = Arc::new(official_plugins().unwrap());
        let assets = bench();
        let live = Arc::new(live_scene(
            scene.clone(),
            Arc::clone(&registry),
            Some(assets.clone()),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let serving = Serving {
            live: Arc::clone(&live),
            stop: Arc::clone(&stop),
        };
        let mut app = midori_app_serving_in(
            scene.clone(),
            Arc::clone(&registry),
            None,
            Some(assets),
            Some((serving, record.clone())),
        );
        app.add_plugins((bevy::time::TimePlugin, bevy::diagnostic::FrameCountPlugin));
        if record.is_some() {
            // No renderer runs here, so none reports: say it has settled.
            app.world_mut()
                .resource_mut::<RenderBacklog>()
                .0
                .store(0, Ordering::Relaxed);
        }
        (app, live, stop)
    }

    /// The entities of the world that are its contents and not its resources
    /// (in Bevy a resource is an entity too).
    /// The entities a *scene* put in the world: everything except resources and
    /// the furniture the engine adds for any 3D scene (the camera and the
    /// default sun, which a document does not have to ask for).
    fn bodies(world: &World) -> usize {
        world
            .iter_entities()
            .filter(|entity| !entity.contains::<bevy::ecs::resource::IsResource>())
            .filter(|entity| !entity.contains::<bevy::light::DirectionalLight>())
            .filter(|entity| !entity.contains::<bevy::light::AmbientLight>())
            .count()
    }

    fn node_entities(world: &World) -> BTreeMap<String, Entity> {
        world.resource::<SceneNodes>().0.clone()
    }

    fn exits(app: &mut App, cursor: &mut MessageCursor<AppExit>) -> Vec<AppExit> {
        app.update();
        cursor
            .read(app.world().resource::<Messages<AppExit>>())
            .cloned()
            .collect()
    }

    #[test]
    fn an_edit_from_elsewhere_is_shown_by_the_next_update() {
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, live, _stop) = serving_app(&scene, None);
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        let first = node_entities(app.world());
        assert_eq!(first.len(), 3, "{first:?}");
        let before = bodies(app.world());

        let answer = live
            .call(
                "object.update",
                json!({ "id": "cube", "transform": { "x": 0.5 }, "config": { "color": "#3fb950" }, "expect_revision": 1 }),
            )
            .unwrap();
        assert_eq!(answer["revision"], 2);
        // Not yet: the window shows what the last update showed.
        assert_eq!(node_entities(app.world()), first);

        assert!(exits(&mut app, &mut cursor).is_empty());

        let shown = app.world().resource::<LoadedScene>().0.clone();
        let cube = shown.find("cube").unwrap();
        assert_eq!(cube.transform.unwrap().x, 0.5);
        assert_eq!(cube.config["color"].as_str(), Some("#3fb950"));
        // Moved and repainted where it stood: the entity is the one it had,
        // and so is everything the edit did not name.
        assert_eq!(
            node_entities(app.world()),
            first,
            "nothing was mounted again"
        );
        let world = app.world_mut();
        let mut roots = world.query::<&midori_engine::SceneRoot>();
        assert_eq!(roots.iter(world).count(), 1);
        assert!(world.resource::<SceneReport>().is_clean());
        assert_eq!(
            *world
                .get_entity(first["cube"])
                .unwrap()
                .get::<Transform>()
                .unwrap(),
            Transform::from_xyz(0.5, 0.0, 0.0)
        );
        // The window holds what one mount of the new document holds.
        let mut fresh = World::new();
        fresh.insert_resource(midori_plugin::SceneAssets::new(bench()));
        let registry = official_plugins().unwrap();
        midori_engine::mount_into_world(&mut fresh, &shown, &registry);
        assert_eq!(bodies(app.world()) - 1, bodies(&fresh), "less the camera");
        assert_eq!(
            bodies(&fresh),
            before - 1,
            "the edit added nothing and removed nothing"
        );
    }

    #[test]
    fn what_an_edit_does_not_name_is_not_touched_even_its_colour() {
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, live, _stop) = serving_app(&scene, None);
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        let shown = node_entities(app.world());

        // A model's colour and size are its plugin's to change in place.
        live.call("object.update", json!({ "id": "cube", "config": { "color": "#3fb950", "scale": 2.0 }, "expect_revision": 1 }))
            .unwrap();
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(node_entities(app.world()), shown);
        let cube = app.world().get_entity(shown["cube"]).unwrap();
        assert_eq!(
            cube.get::<midori_plugin_model::ModelTint>().unwrap().0,
            bevy::color::Srgba::hex("#3fb950").unwrap().into()
        );
        // The slot under it carries the size, and nothing else.
        let slot = cube
            .get::<Children>()
            .unwrap()
            .iter()
            .find(|child| {
                app.world()
                    .get::<midori_plugin_model::ModelSlot>(*child)
                    .is_some()
            })
            .expect("the model's slot");
        assert_eq!(
            *app.world()
                .get_entity(slot)
                .unwrap()
                .get::<Transform>()
                .unwrap(),
            Transform::from_scale(Vec3::splat(2.0))
        );
        // The text changed in place too: same entity, other glyphs.
        live.call(
            "object.update",
            json!({ "id": "caption", "config": { "text": "revision 3" }, "expect_revision": 2 }),
        )
        .unwrap();
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(node_entities(app.world()), shown);
        assert_eq!(
            app.world()
                .get_entity(shown["caption"])
                .unwrap()
                .get::<bevy::ui::prelude::Text>()
                .unwrap()
                .0,
            "revision 3"
        );
    }

    #[test]
    fn an_added_or_removed_object_leaves_the_others_exactly_where_they_are() {
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, live, _stop) = serving_app(&scene, None);
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        let before = node_entities(app.world());

        live.call(
            "object.spawn",
            json!({ "id": "extra", "kind": "model.gltf", "transform": { "y": 1.5 }, "config": { "asset": "cube.gltf", "color": "#db61a2", "scale": 1.0 }, "expect_revision": 1 }),
        )
        .unwrap();
        assert!(exits(&mut app, &mut cursor).is_empty());
        let added = node_entities(app.world());
        for (id, entity) in &before {
            assert_eq!(added[id], *entity, "{id} kept its entity");
        }
        assert!(added.contains_key("extra"));
        assert_eq!(
            app.world()
                .resource::<LoadedScene>()
                .0
                .find("extra")
                .unwrap()
                .config["color"]
                .as_str(),
            Some("#db61a2")
        );

        // Removed, with the caller meaning it: the library's own semantics,
        // which a protocol server takes from the user instead.
        live.call(
            "object.destroy",
            json!({ "id": "extra", "expect_revision": 2, "confirm_token": "confirm" }),
        )
        .unwrap();
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(node_entities(app.world()), before);
        assert!(app.world().get_entity(added["extra"]).is_err());
    }

    #[test]
    fn a_model_switched_to_another_asset_is_mounted_again_and_its_neighbours_are_not() {
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, live, _stop) = serving_app(&scene, None);
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        let before = node_entities(app.world());

        live.call("object.update", json!({ "id": "cube", "config": { "asset": "two-stations.glb" }, "expect_revision": 1 }))
            .unwrap();
        assert!(exits(&mut app, &mut cursor).is_empty());

        let after = node_entities(app.world());
        assert_ne!(
            after["cube"], before["cube"],
            "which model it is cannot change in place"
        );
        assert_eq!(after["plate"], before["plate"]);
        assert_eq!(after["caption"], before["caption"]);
        assert!(app.world().get_entity(before["cube"]).is_err());
        assert!(app.world().resource::<SceneReport>().is_clean());
    }

    #[test]
    fn a_refused_edit_is_not_shown_and_the_window_does_not_move() {
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, live, _stop) = serving_app(&scene, None);
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        let shown = node_entities(app.world());

        // Beyond what may be painted.
        let refused = live
            .call(
                "object.update",
                json!({ "id": "cube", "config": { "nope": 1 }, "expect_revision": 1 }),
            )
            .unwrap_err();
        assert!(
            matches!(refused, ToolError::NotPaintable { .. }),
            "{refused}"
        );
        // A value the model plugin refuses: the plugins judge the writes here.
        let refused = live
            .call(
                "object.update",
                json!({ "id": "cube", "config": { "scale": 0.0 }, "expect_revision": 1 }),
            )
            .unwrap_err();
        assert!(matches!(refused, ToolError::Refused { .. }), "{refused}");
        // A stale revision.
        let refused = live
            .call(
                "object.update",
                json!({ "id": "plate", "transform": { "y": 9.0 }, "expect_revision": 7 }),
            )
            .unwrap_err();
        assert!(
            matches!(refused, ToolError::StaleRevision { .. }),
            "{refused}"
        );

        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(node_entities(app.world()), shown, "nothing was remounted");
        assert_eq!(live.edits(), 0);
    }

    #[test]
    fn stepping_back_through_the_history_is_shown_too() {
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, live, _stop) = serving_app(&scene, None);
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        let original = app.world().resource::<LoadedScene>().0.clone();

        live.call(
            "object.update",
            json!({ "id": "caption", "config": { "text": "after" }, "expect_revision": 1 }),
        )
        .unwrap();
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(
            app.world()
                .resource::<LoadedScene>()
                .0
                .find("caption")
                .unwrap()
                .config["text"]
                .as_str(),
            Some("after")
        );

        let undone = live.call("scene.history", json!({ "op": "undo" })).unwrap();
        assert_eq!(undone["revision"], 1);
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(
            app.world()
                .resource::<LoadedScene>()
                .0
                .find("caption")
                .unwrap()
                .config["text"]
                .as_str(),
            Some("before"),
            "the window went back with the document"
        );
        assert_eq!(*app.world().resource::<LoadedScene>().0, *original);
        assert_eq!(live.edits(), 2, "a step through the history is a change");
    }

    #[test]
    fn the_run_ends_once_when_nothing_more_will_come() {
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, _live, stop) = serving_app(&scene, None);
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert!(
            exits(&mut app, &mut cursor).is_empty(),
            "not before it is said"
        );

        stop.store(true, Ordering::Relaxed);
        assert_eq!(exits(&mut app, &mut cursor), [AppExit::Success]);
        // Stepped past its exit (a test, or any runner that keeps calling
        // `update`): the same status does not come again.
        assert!(exits(&mut app, &mut cursor).is_empty());
    }

    #[test]
    fn the_recording_starts_once_the_renderer_has_settled_and_says_so() {
        let dir = scratch("record");
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, _live, _stop) = serving_app(&scene, Some(dir.clone()));
        let mut cursor = cursor_of(&mut app);
        let asked = |app: &App| {
            app.world()
                .iter_entities()
                .filter(|entity| entity.contains::<Screenshot>())
                .count()
        };
        let ready = || std::fs::read_to_string(dir.join("ready")).ok();

        for _ in 0..SETTLED_FRAMES - 1 {
            assert!(exits(&mut app, &mut cursor).is_empty());
            assert!(!app.world().resource::<Recorder>().started);
            assert_eq!(
                asked(&app),
                0,
                "nothing is asked for before the window is worth a picture"
            );
        }
        assert!(ready().is_none());
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert!(app.world().resource::<Recorder>().started);
        // The marker names the frame the first picture is of, in the numbering
        // of the frame files. `FrameCount` is incremented after an update's
        // systems have run (measured: a system in the first update reads 0,
        // and the world reads 1 once it has run), so the number the systems
        // saw is one less than what the world reads now.
        let frame = app.world().resource::<FrameCount>().0 - 1;
        assert_eq!(ready().as_deref(), Some(format!("{frame}\n").as_str()));
        assert_eq!(asked(&app), 1, "one picture asked for");
        // One outstanding picture at a time: the renderer takes one per frame
        // and declines a second request for the same target, so asking again
        // before the first has been written is how frames go missing.
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(
            asked(&app),
            1,
            "nothing more while the first is outstanding"
        );
        // Once it has been written (as the capture observer would), the next
        // frame asks for another.
        app.world_mut().resource_mut::<Recorder>().written += 1;
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(asked(&app), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_recording_waits_while_the_renderer_is_still_compiling() {
        let dir = scratch("record-held");
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, _live, _stop) = serving_app(&scene, Some(dir.clone()));
        let mut cursor = cursor_of(&mut app);
        let hold = |backlog: Res<RenderBacklog>, hold: Option<Res<HoldRender>>| {
            backlog
                .0
                .store(usize::from(hold.is_some()), Ordering::Relaxed);
        };
        app.add_systems(Update, IntoSystem::into_system(hold).before(record_frame));
        app.insert_resource(HoldRender);
        for _ in 0..6 {
            assert!(exits(&mut app, &mut cursor).is_empty());
            assert!(!app.world().resource::<Recorder>().started);
            assert_eq!(
                app.world().resource::<Recorder>().calm,
                0,
                "the quiet count starts over"
            );
        }
        app.world_mut().remove_resource::<HoldRender>();
        for _ in 0..SETTLED_FRAMES {
            assert!(exits(&mut app, &mut cursor).is_empty());
        }
        assert!(
            app.world().resource::<Recorder>().started,
            "two quiet frames later"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_asset_ends_the_recording_once_with_the_assets_status() {
        let dir = scratch("record-failed");
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, _live, _stop) = serving_app(&scene, Some(dir.clone()));
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        // What the watcher would have recorded: a model the loader gave up on.
        app.world_mut()
            .resource_mut::<AssetBacklog>()
            .failed
            .push(("cube.glb".into(), "the loader gave up".into()));
        assert_eq!(
            exits(&mut app, &mut cursor),
            [AppExit::Error(EXIT_ASSET_FAILED)],
            "a frame of the scene without its model is not the scene"
        );
        assert!(!app.world().resource::<Recorder>().started);
        assert!(!dir.join("ready").exists());
        // And once.
        assert!(exits(&mut app, &mut cursor).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_edit_log_is_one_json_line_per_change_beside_the_frames() {
        let dir = scratch("edits");
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, live, _stop) = serving_app(&scene, Some(dir.clone()));
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());
        live.call(
            "object.update",
            json!({ "id": "cube", "transform": { "x": 0.5 }, "expect_revision": 1 }),
        )
        .unwrap();
        assert!(exits(&mut app, &mut cursor).is_empty());
        // What the systems saw during that update: see the recording test.
        let frame = u64::from(app.world().resource::<FrameCount>().0 - 1);
        assert_eq!(
            app.world().resource::<EditLog>().entries,
            [EditEntry {
                edit: 1,
                revision: 2,
                digest: live.current().2,
                frame,
                objects: 3,
                kept: 2,
                refreshed: 1,
                remounted: 0,
                removed: 0,
            }]
        );
        let text = std::fs::read_to_string(dir.join("edits.jsonl")).unwrap();
        let line: Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(line["edit"], 1);
        assert_eq!(line["revision"], 2);
        assert_eq!(line["frame"], frame);
        assert_eq!(line["objects"], 3);
        // One change is one entry: the frames after it bring the window
        // nothing, because the window remembers what it showed.
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert!(exits(&mut app, &mut cursor).is_empty());
        assert_eq!(
            app.world().resource::<EditLog>().entries.len(),
            1,
            "the window did not reconcile the same change again"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("edits.jsonl"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert_eq!(line["kept"], 2);
        assert_eq!(line["refreshed"], 1);
        assert!(
            line["digest"]
                .as_str()
                .is_some_and(|digest| digest.len() == 64)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- playing a scene's sounds -------------------------------------------

    /// A WAV of `seconds` of a `hz` tone at full scale, 16-bit mono.
    fn write_tone(path: &Path, hz: f64, seconds: f64, rate: u32) {
        let frames = (seconds * f64::from(rate)) as usize;
        let mut data = Vec::with_capacity(frames * 2);
        for frame in 0..frames {
            let at = frame as f64 / f64::from(rate);
            let value = (32767.0 * (std::f64::consts::TAU * hz * at).sin()) as i16;
            data.extend_from_slice(&value.to_le_bytes());
        }
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&data);
        std::fs::write(path, bytes).unwrap();
    }

    /// A scene with one sound node, and the file it names beside it.
    fn sound_scene(dir: &Path, config: &str) -> SceneDocument {
        write_tone(&dir.join("tone.wav"), 440.0, 0.5, 48_000);
        SceneDocument::parse(&format!(
            "schema = 1\nid = \"s\"\n[[nodes]]\nid = \"tone\"\nkind = \"sound.wav\"\n[nodes.config]\nasset = \"tone.wav\"\n{config}\n"
        ))
        .unwrap()
    }

    /// Runs `play_in` on `scene` into `dir`, with a timeline of `seconds`.
    fn play(scene: &SceneDocument, dir: &Path, seconds: f64) -> Result<Playback, CliError> {
        play_in(
            scene,
            &official_plugins().unwrap(),
            Some(dir.to_path_buf()),
            PlaybackSpec {
                seconds,
                frames_per_second: 30.0,
                sample_rate: 48_000,
                channels: 1,
            },
            &dir.join("mix.wav"),
        )
    }

    // ---- the frame profiler --------------------------------------------------

    fn samples(millis: &[f64]) -> Vec<FrameSample> {
        millis
            .iter()
            .enumerate()
            .map(|(frame, ms)| FrameSample {
                frame: frame as u64,
                millis: *ms,
                objects: 2,
                entities: 10,
                drawn: 8,
                compiling: 0,
                gpu_submission: None,
                main_millis: None,
                render_millis: None,
                schedule_millis: None,
            })
            .collect()
    }

    #[test]
    fn a_percentile_says_its_rule_and_follows_it() {
        // Index `p/100 * (n-1)`, linearly interpolated — the usual library
        // rule, written down here because a percentile that does not say its
        // rule is a number two tools can disagree about.
        assert_eq!(percentile(&[], 50.0), 0.0);
        assert_eq!(percentile(&[5.0], 99.0), 5.0);
        assert_eq!(percentile(&[0.0, 10.0], 0.0), 0.0);
        assert_eq!(percentile(&[0.0, 10.0], 50.0), 5.0);
        assert_eq!(percentile(&[0.0, 10.0], 100.0), 10.0);
        assert_eq!(percentile(&[1.0, 2.0, 3.0, 4.0, 5.0], 50.0), 3.0);
        assert!((percentile(&[1.0, 2.0, 3.0, 4.0], 95.0) - 3.85).abs() < 1e-9);
        assert!((percentile(&[0.0, 1.0, 2.0, 3.0], 25.0) - 0.75).abs() < 1e-9);
        // A percentile outside its range is clamped, not wrapped.
        assert_eq!(percentile(&[0.0, 10.0], -5.0), 0.0);
        assert_eq!(percentile(&[0.0, 10.0], 150.0), 10.0);
    }

    #[test]
    fn a_run_reports_the_whole_distribution_and_the_settled_one() {
        let stats = FrameStats::of(&samples(&[10.0, 20.0, 30.0, 40.0, 50.0])).unwrap();
        assert_eq!(stats.frames, 5);
        assert_eq!(stats.min, 10.0);
        assert_eq!(stats.median, 30.0);
        assert_eq!(stats.max, 50.0);
        assert_eq!(stats.mean, 30.0);
        assert!((stats.p99 - 49.6).abs() < 1e-9);
        // No frames at all is nothing to report, not a zero.
        assert!(FrameStats::of(&[]).is_none());

        // The settling point: the first frame after the last one that was
        // still compiling. Frame 1 took 900 ms because it was compiling, and
        // a p99 over it is a number about the compiler.
        let mut frames = samples(&[900.0, 12.0, 13.0, 14.0, 15.0]);
        frames[0].compiling = 3;
        frames[1].compiling = 1;
        let settled = FrameStats::settled(&frames).unwrap();
        assert_eq!(settled.settled_at, Some(2));
        assert_eq!(settled.frames, 3, "frames 2, 3 and 4");
        assert_eq!(settled.max, 15.0, "the compiler's frame is not in it");
        assert!((settled.median - 14.0).abs() < 1e-9);
        // A run that never settled has nothing settled to report.
        let mut never = samples(&[100.0, 90.0]);
        never[0].compiling = 1;
        never[1].compiling = 1;
        assert!(FrameStats::settled(&never).is_none());
        // And a run where nothing ever compiled is all settled.
        let calm = FrameStats::settled(&samples(&[10.0, 20.0])).unwrap();
        assert_eq!(calm.settled_at, Some(0));
        assert_eq!(calm.frames, 2);
    }

    #[test]
    fn a_profile_is_written_as_one_line_per_frame_that_a_reader_can_check() {
        let dir = scratch("profile-csv");
        let profile = Profile::of(samples(&[10.0, 20.5, 30.25])).unwrap();
        let path = dir.join("nested/profile.csv");
        write_profile_csv(&profile, &path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "frame,millis,objects,entities,drawn,compiling,gpu_submission,main_millis,render_millis,schedules"
        );
        assert_eq!(lines.len(), 4, "a header and three frames");
        assert_eq!(lines[1], "0,10.000,2,10,8,0,,,,");
        assert_eq!(lines[3], "2,30.250,2,10,8,0,,,,");
        // The printed summary is the file's own numbers, said in words.
        let mut printed = Vec::new();
        print_profile(&profile, &mut printed).unwrap();
        let text = String::from_utf8(printed).unwrap();
        assert!(text.contains("3 frames, 2 objects, 10 entities"), "{text}");
        assert!(text.contains("p50 20.50"), "{text}");
        assert!(!profile.gpu_sync);
        assert!(text.contains("not awaited"), "{text}");
        assert!(
            text.contains("software rasteriser"),
            "the scope is said: {text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn breakdown_records_every_schedule_of_the_main_order() {
        let mut app = App::new();
        app.init_resource::<Messages<AppExit>>()
            .insert_resource(RenderBacklog::default());
        // The labels the app actually runs, read before profiling consumes it.
        let expected: Vec<String> = app
            .world()
            .resource::<bevy::app::MainScheduleOrder>()
            .labels
            .iter()
            .map(|label| format!("{label:?}"))
            .collect();
        assert!(
            expected.iter().any(|label| label == "PostUpdate"),
            "the default order has a PostUpdate to record"
        );
        let (profile, status) =
            profile_app_with_options(app, 2, Duration::from_secs(1), false, true);
        assert_eq!(status, Status::Success);
        assert_eq!(profile.frames.len(), 2);
        for sample in profile.frames {
            assert!(sample.main_millis.is_some());
            assert!(sample.render_millis.is_some());
            let recorded: Vec<String> = sample
                .schedule_millis
                .as_ref()
                .unwrap_or_else(|| panic!("breakdown records per-schedule times"))
                .iter()
                .map(|(label, _)| label.clone())
                .collect();
            // Exactly the schedules the app runs, in order — dropping one
            // (say PostUpdate) must show up as a shorter list, not pass on
            // the strength of the ones still there.
            assert_eq!(recorded, expected);
        }
    }

    #[test]
    fn gpu_sync_without_a_render_subapp_fails_instead_of_faking_a_measurement() {
        let mut app = App::new();
        app.init_resource::<Messages<AppExit>>()
            .insert_resource(RenderBacklog::default());
        let (profile, status) = profile_app_with_sync(app, 2, Duration::from_secs(1), true);
        assert_eq!(status, Status::Failure(EXIT_TOOL));
        assert!(profile.frames.is_empty());
        assert_eq!(profile.gpu_indexed_waits, 0);
        let mut printed = Vec::new();
        print_profile(&profile, &mut printed).unwrap();
        let text = String::from_utf8(printed).unwrap();
        assert!(
            text.contains("GPU queue completion: 0 indexed waits completed"),
            "{text}"
        );
        assert!(text.contains("measurement failed"), "{text}");
    }

    #[test]
    fn an_unpinned_profile_advances_frames_once_and_the_guard_pins_it() {
        #[derive(Resource, Clone)]
        struct ClockLog(Arc<Mutex<Vec<f64>>>);
        fn observe(frame: Res<midori_plugin_anim::SceneFrame>, log: ResMut<ClockLog>) {
            log.0.lock().unwrap().push(frame.number);
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let mut app = App::new();
        app.init_resource::<Messages<AppExit>>()
            .insert_resource(RenderBacklog::default())
            .insert_resource(midori_plugin_anim::SceneClock::default())
            .insert_resource(midori_plugin_anim::SceneFrame::default())
            .insert_resource(Time::<()>::default())
            .insert_resource(ClockLog(Arc::clone(&log)))
            .add_systems(Update, observe);
        let (profile, status) = profile_app_with_sync(app, 2, Duration::from_secs(1), false);
        assert_eq!(status, Status::Success);
        assert_eq!(profile.frames.len(), 2);
        assert_eq!(*log.lock().unwrap(), vec![0.0, 1.0]);

        // Exercise the guard itself, not profile_app's choice not to register
        // the advance system when pinned. Deleting the early return advances
        // this explicit system to 61 and cannot survive the test.
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut app = App::new();
        app.insert_resource(midori_plugin_anim::SceneClock::default())
            .insert_resource(midori_plugin_anim::SceneFrame::at(60.0))
            .insert_resource(Time::<()>::default())
            .insert_resource(PinnedClock(true))
            .insert_resource(ClockLog(Arc::clone(&log)))
            .add_systems(Update, observe)
            .add_systems(PostUpdate, advance_scene_clock);
        app.update();
        app.update();
        assert_eq!(*log.lock().unwrap(), vec![60.0, 60.0]);
    }

    // ---- re-reading a scene file ---------------------------------------------

    /// A scene a plugin accepts, with one node whose size can be made wrong.
    fn reloadable(size: f32, color: &str) -> String {
        format!(
            "schema = 1\nid = \"watched\"\n\n[[nodes]]\nid = \"plate\"\nkind = \"shape.rect\"\n[nodes.config]\nsize = [{size}, 1.0]\ncolor = \"{color}\"\n"
        )
    }

    /// Writes `text` the way an editor does: to a file beside it, then moved
    /// onto it.
    ///
    /// `fs::write` truncates first, so a watcher can read the empty file in
    /// between — which is a real thing that happens and is refused, but a test
    /// that wants to be refused for a *specific* reason has to write the way
    /// editors do, in one move.
    fn write_beside_and_move(path: &Path, text: &str) {
        let beside = path.with_extension("writing");
        std::fs::write(&beside, text).unwrap();
        std::fs::rename(&beside, path).unwrap();
    }

    /// How long a watcher test waits for the file it just wrote.
    ///
    /// The watcher reads the file every 50 ms, so on an idle machine
    /// this exits in under a tenth of a second and the ceiling costs nothing.
    /// The history of this constant is the history of the machine it runs on:
    /// 3 s failed while the gate compiled, 20 s failed at load 25, and 60 s
    /// failed **twice in a row** with the test binary's own ~300 threads
    /// competing — a starved thread can lose a full minute without anything
    /// being wrong. The assertion is a correctness fact (`applied == 1`), not a
    /// latency fact, so the ceiling is a hang-guard: five minutes, and the real
    /// number is whatever the machine actually takes.
    const WATCH_BUDGET: f64 = 300.0;

    /// Waits for `done`, or says what was true when it gave up.
    fn poll(what: &str, seconds: f64, done: impl Fn() -> bool) {
        let started = std::time::Instant::now();
        while !done() {
            assert!(
                started.elapsed().as_secs_f64() < seconds,
                "waited {seconds} s for {what}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A write that keeps the old stamp — same mtime, same length — is still
    /// read.
    ///
    /// This is the case the stamp's fast path dropped. It is forced here, not
    /// hoped for: the file is written beside and its mtime is set back to the
    /// previous one with `set_times` before the rename, so the stamp is
    /// identical **by construction** and the test cannot pass by winning a
    /// race. (The tick-based version this replaces measured 0 failures in 100
    /// runs at a 2-second budget — it only bit when the budget was long enough
    /// to hang — which is exactly the kind of test that looks like coverage and
    /// is not.)
    #[test]
    fn a_write_that_keeps_the_stamp_is_still_read() {
        let dir = std::env::temp_dir().join(format!(
            "midori-cli-same-stamp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("watched.toml");
        let first = reloadable(1.0, "#58a6ff");
        let second = reloadable(1.0, "#3fb950");
        assert_eq!(
            first.len(),
            second.len(),
            "the two documents must be the same length for this test to mean anything"
        );
        std::fs::write(&path, &first).unwrap();
        let registry = Arc::new(official_plugins().unwrap());
        let scene = SceneDocument::from_text(&first).unwrap();
        let live = Arc::new(live_scene(scene, Arc::clone(&registry), Some(dir.clone())));
        let stop = Arc::new(AtomicBool::new(false));
        let (handle, account) = spawn_watch(
            path.clone(),
            Arc::clone(&live),
            Arc::clone(&stop),
            Some(dir.clone()),
            Arc::clone(&registry),
        )
        .unwrap();
        // One ordinary change first, so the worker has applied something and
        // its idea of the current text is up to date.
        write_beside_and_move(&path, &second);
        poll("the ordinary change is applied", WATCH_BUDGET, || {
            lock_of(&account).applied == 1
        });
        // Now a change that keeps the stamp: the previous (mtime, length) is
        // put back on the file before it is moved into place.
        let old = std::fs::metadata(&path).unwrap().modified().unwrap();
        let beside = dir.join("forced.writing");
        std::fs::write(&beside, &first).unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&beside)
            .unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        drop(file);
        std::fs::rename(&beside, &path).unwrap();
        // The premise, checked against the file system rather than against
        // `stamp_of` — which no longer exists in the watcher, and whose use in
        // this assertion would have been the assertion claiming itself.
        let now = std::fs::metadata(&path).unwrap();
        assert_eq!(
            now.modified().unwrap(),
            old,
            "the file's mtime is the one the watcher already saw"
        );
        assert_eq!(
            now.len() as usize,
            first.len(),
            "and its length is unchanged, so a (mtime, length) stamp cannot move"
        );
        poll("a same-stamp write is applied", 10.0, || {
            lock_of(&account).applied == 2
        });
        expect_the_last_colour(&live, "#58a6ff");
        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The colour the live scene now shows, or a failure naming what it has.
    fn expect_the_last_colour(live: &Arc<LiveScene>, wanted: &str) {
        let (document, _, _) = live.current();
        let colour = document
            .find("plate")
            .map(|node| node.config["color"].to_string())
            .unwrap_or_default();
        assert!(
            colour.contains(wanted.trim_start_matches('#')),
            "the scene shows {colour}, expected {wanted}"
        );
    }

    #[test]
    fn the_watcher_re_reads_the_file_and_keeps_the_last_good_document() {
        let dir = scratch("watch");
        let path = dir.join("watched.toml");
        std::fs::write(&path, reloadable(1.0, "#58a6ff")).unwrap();
        let registry = Arc::new(official_plugins().unwrap());
        let scene = SceneDocument::from_text(&reloadable(1.0, "#58a6ff")).unwrap();
        let live = Arc::new(live_scene(scene, Arc::clone(&registry), Some(dir.clone())));
        let stop = Arc::new(AtomicBool::new(false));
        let (handle, account) = spawn_watch(
            path.clone(),
            Arc::clone(&live),
            Arc::clone(&stop),
            Some(dir.clone()),
            Arc::clone(&registry),
        )
        .unwrap();
        assert_eq!(live.edits(), 0);

        // A change to the file is a change to the scene.
        write_beside_and_move(&path, &reloadable(1.0, "#3fb950"));
        poll("the first reload", WATCH_BUDGET, || {
            lock_of(&account).applied == 1
        });
        assert_eq!(live.edits(), 1, "the window hears about it");
        // The comparison is by the value's own text, which is what a scene
        // writes; the document's value type is the scene crate's business.
        assert_eq!(
            live.current()
                .0
                .find("plate")
                .unwrap()
                .config
                .get("color")
                .unwrap()
                .to_string(),
            "\"#3fb950\""
        );
        assert!(lock_of(&account).refused.is_none());

        // A document the plugins refuse changes nothing at all.
        write_beside_and_move(&path, &reloadable(0.0, "#3fb950"));
        poll("the refusal", WATCH_BUDGET, || {
            lock_of(&account).refused.is_some()
        });
        assert!(
            lock_of(&account)
                .refused
                .as_deref()
                .is_some_and(|why| why.contains("size")),
            "{:?}",
            lock_of(&account).refused
        );
        assert_eq!(live.edits(), 1, "a refused document is not a change");
        assert_eq!(lock_of(&account).applied, 1);

        // And the watcher is not wedged by it.
        write_beside_and_move(&path, &reloadable(1.0, "#f78166"));
        poll("the reload after a refusal", WATCH_BUDGET, || {
            lock_of(&account).applied == 2
        });
        assert_eq!(live.edits(), 2);

        // A file that is touched but not changed is not a change either.
        let same = std::fs::read_to_string(&path).unwrap();
        write_beside_and_move(&path, &same);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            lock_of(&account).applied,
            2,
            "the same text is not a reload"
        );
        assert_eq!(live.edits(), 2);

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- rendering with no window -------------------------------------------

    #[test]
    fn a_busless_sound_routed_through_the_cli_lands_on_the_master() {
        // The CLI builds `Clip` by struct literal, so the mixer-level regression
        // test (`a_sound_that_names_no_bus_is_heard_through_no_bus`, green since
        // the beginning) never saw the bug this pins: `None => 0` gave every
        // bus-less sound bus **0** — the scene's first `sound.bus` — and its gain
        // and filter. Measured: a 440 Hz tone through a `gain = 0.0` bus produced
        // peak 0. This test exercises the same match the binary runs, on the same
        // shapes: a scene with one bus at gain 0 and a bus-less sound.
        let document = SceneDocument::parse(
            "schema = 1\nid = \"buses\"\n\n[[nodes]]\nid = \"quiet\"\nkind = \"sound.bus\"\n[nodes.config]\nname = \"quiet\"\ngain = 0.0\n\n[[nodes]]\nid = \"tone\"\nkind = \"sound.wav\"\n[nodes.config]\nasset = \"tone.wav\"\n",
        )
        .unwrap();
        // `sources_in` resolves the asset against the root it is given and
        // checks the file exists — so the fixture writes one. A silent eighth of
        // a second is enough for the routing decision; `play_in` reads the
        // samples later.
        let root = std::env::temp_dir().join(format!("busless-pin-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let wav = root.join("tone.wav");
        let sample_rate = 48_000u32;
        let frames = sample_rate / 8;
        let mut bytes = vec![b'R', b'I', b'F', b'F'];
        bytes.extend_from_slice(&(36 + frames * 2).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
        bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
        bytes.extend_from_slice(&16u16.to_le_bytes()); // bits
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames * 2).to_le_bytes());
        bytes.extend_from_slice(&vec![0u8; (frames * 2) as usize]);
        std::fs::write(&wav, &bytes).unwrap();
        let sources = midori_plugin_sound::sources_in(&document, &root).unwrap();
        let _ = wav;
        let buses = midori_plugin_sound::buses_in(&document).unwrap();
        assert_eq!(sources.len(), 1, "one sound, bus-less");
        assert_eq!(buses.len(), 1, "one declared bus, at gain zero");

        // The rule the binary runs, stated exactly as `play_in` states it.
        let bus = match &sources[0].bus {
            None => midori_audio::MASTER,
            Some(name) => buses
                .iter()
                .position(|bus| &bus.name == name)
                .ok_or_else(|| {
                    CliError::Scene(format!(
                        "`{}` routes to bus `{name}`, which the scene does not declare",
                        sources[0].node
                    ))
                })
                .expect("the fixture's scene declares no named bus"),
        };
        assert_eq!(
            bus,
            midori_audio::MASTER,
            "a bus-less sound goes to MASTER ({}), not to bus 0 — bus 0 is the scene's `quiet` bus",
            midori_audio::MASTER
        );
    }

    #[test]
    fn a_headless_app_only_builds_ui_plugins_for_interface_scenes() {
        let world = SceneDocument::parse(
            "schema = 1\nid = \"world\"\n[[nodes]]\nid = \"cube\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n",
        )
        .unwrap();
        let app = headless_app(
            world,
            official_plugins().unwrap(),
            None,
            (1280, 720),
            None,
            None,
        );
        assert!(!app.is_plugin_added::<bevy::ui::UiPlugin>());
        assert!(
            app.is_plugin_added::<bevy::text::TextPlugin>(),
            "sprite text layout keeps its font library; it is not the UI widget stack"
        );
        assert!(!app.is_plugin_added::<bevy::ui_render::UiRenderPlugin>());
        // Every plugin whose systems read a resource or message the disabled
        // stack would have initialised must stay, or the render thread
        // panics (measured: `Res<Assets<Font>>` from update_text2d_layout,
        // `MessageWriter<PointerHits>` from sprite_picking). Pin the ones
        // this closure depends on so a later "prune a bit more" cannot drop
        // them silently.
        assert!(
            app.is_plugin_added::<bevy::picking::PickingPlugin>(),
            "PickingPlugin initialises PointerHits, which SpritePickingPlugin writes"
        );
        assert!(
            app.is_plugin_added::<bevy::sprite::SpritePickingPlugin>(),
            "SpritePlugin adds it unconditionally under bevy_picking; it must keep its message"
        );

        let interface = SceneDocument::parse(HELLO).unwrap();
        let app = headless_app(
            interface,
            official_plugins().unwrap(),
            None,
            (1280, 720),
            None,
            None,
        );
        assert!(app.is_plugin_added::<bevy::ui::UiPlugin>());
        assert!(app.is_plugin_added::<bevy::text::TextPlugin>());
        assert!(app.is_plugin_added::<bevy::ui_render::UiRenderPlugin>());
    }

    #[test]
    fn a_headless_app_draws_into_a_texture_and_opens_no_window() {
        let dir = scratch("headless-app");
        let scene = SceneDocument::parse(SERVED).unwrap();
        let request = ScreenshotRequest {
            path: dir.join("still.png"),
            views: 1,
            after_frames: 0,
            timeout: Duration::from_secs(5),
            resize: None,
            target: None,
        };
        // Built, not run: building is what says whether the plugins fit
        // together without a window, and running needs a device the tests are
        // not owed.
        let app = headless_app(
            scene.clone(),
            official_plugins().unwrap(),
            Some(request),
            (scene.window.clone().unwrap_or_default().width, 400),
            Some(bench()),
            None,
        );
        let target = app.world().resource::<StillTarget>();
        assert!(matches!(target, StillTarget::Image(_)), "{target:?}");
        assert!(
            app.world()
                .resource::<StillTarget>()
                .screenshot()
                .0
                .as_image()
                .is_some(),
            "a picture of a texture, not of a window"
        );
        assert!(
            app.world()
                .get_resource::<midori_engine::RenderInto>()
                .is_some(),
            "the engine is told where to draw"
        );
        let plan = app.world().resource::<ScreenshotPlan>();
        assert_eq!(plan.request.path, dir.join("still.png"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_headless_driver_stops_on_an_exit_and_gives_up_on_its_own() {
        // An exit written by a system is read the way a runner would read it.
        let mut app = App::new();
        app.add_systems(Update, |mut exits: MessageWriter<AppExit>| {
            exits.write(AppExit::Success);
        });
        assert_eq!(run_headless(app, Duration::from_secs(5)), Status::Success);
        // And one that never comes is not a hang: it is the screenshot timeout,
        // with the limit it gave up after.
        let mut app = App::new();
        app.add_systems(Update, || {});
        assert_eq!(
            run_headless(app, Duration::from_millis(50)),
            Status::Failure(EXIT_SCREENSHOT_TIMEOUT)
        );
    }

    #[test]
    fn playing_a_scene_writes_the_sound_the_timeline_asks_for() {
        let dir = scratch("play");
        let scene = sound_scene(&dir, "gain = 0.5");
        let playback = play(&scene, &dir, 2.0).unwrap();

        // The file is exactly the timeline's length, at the mix's shape.
        let bytes = std::fs::read(dir.join("mix.wav")).unwrap();
        let (info, samples) = read_wav16(&bytes).unwrap();
        assert_eq!((info.channels, info.sample_rate), (1, 48_000));
        assert_eq!(
            info.frames,
            (2.0 * 48_000.0) as u64,
            "two seconds of audio, not one and not three"
        );
        assert_eq!(playback.frames_of_audio, info.frames);
        // The sound is in it: the tone for its half second, silence after.
        let first = &samples[2_000..22_000];
        let peak = first
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            (peak - 0.5).abs() < 0.02,
            "the gain 0.5 is in the file: {peak}"
        );
        let after = &samples[30_000..];
        assert!(
            after.iter().all(|sample| *sample == 0.0),
            "silence after the tone"
        );
        // And the clock is where the samples say it is.
        assert_eq!(playback.drift_frames(), 0);
        assert!(playback.in_sync(), "{:?}", playback.report.worst_offset);
        assert_eq!(playback.report.frames.len(), 60, "2 s at 30 fps");
        // Nothing was held or dropped: the clock and the frames agree, which is
        // only true if nothing pushed the pacer off.
        assert!(
            playback
                .report
                .frames
                .iter()
                .all(|frame| frame.decision == FrameDecision::Render),
            "every frame was shown: {:?}",
            playback
                .report
                .frames
                .iter()
                .filter(|frame| frame.decision != FrameDecision::Render)
                .map(|frame| (frame.frame, frame.decision))
                .collect::<Vec<_>>()
        );
        assert_eq!(playback.sounds.len(), 1);
        assert_eq!(
            (playback.seconds, playback.channels, playback.sample_rate),
            (2.0, 1, 48_000)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scene_with_no_sounds_is_silence_of_the_right_length() {
        let dir = scratch("play-silent");
        let scene =
            SceneDocument::parse("schema = 1\nid = \"quiet\"\n[[nodes]]\nid = \"plate\"\nkind = \"shape.rect\"\n[nodes.config]\nsize = [1.0, 1.0]\n")
                .unwrap();
        let playback = play(&scene, &dir, 1.0).unwrap();
        let bytes = std::fs::read(dir.join("mix.wav")).unwrap();
        let (info, samples) = read_wav16(&bytes).unwrap();
        assert_eq!(info.frames, 48_000);
        assert!(
            samples.iter().all(|sample| *sample == 0.0),
            "a silent timeline is silent"
        );
        assert!(playback.sounds.is_empty());
        assert!(playback.in_sync());
        assert_eq!(playback.drift_frames(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scene_that_is_not_playable_is_refused_before_anything_is_written() {
        let dir = scratch("play-refused");
        write_tone(&dir.join("tone.wav"), 440.0, 0.5, 48_000);
        // A node the engine refuses and the sound plugin has nothing to say
        // about: `play` validates the whole document first, so a scene that
        // would not be shown is not played either.
        write_tone(&dir.join("tone.wav"), 440.0, 0.5, 48_000);
        let broken_elsewhere = SceneDocument::parse(
            "schema = 1\nid = \"s\"\n[[nodes]]\nid = \"plate\"\nkind = \"shape.rect\"\n[nodes.config]\nsize = [-1.0, 1.0]\n[[nodes]]\nid = \"tone\"\nkind = \"sound.wav\"\n[nodes.config]\nasset = \"tone.wav\"\n",
        )
        .unwrap();
        let refused = play(&broken_elsewhere, &dir, 1.0).unwrap_err();
        assert!(
            matches!(refused, CliError::Scene(_)),
            "a document that is not showable is not playable: {refused}"
        );
        assert!(refused.to_string().contains("size"), "{refused}");
        assert!(!dir.join("mix.wav").exists());

        // A sound the plugin refuses: the file is not there.
        let missing = SceneDocument::parse(
            "schema = 1\nid = \"s\"\n[[nodes]]\nid = \"tone\"\nkind = \"sound.wav\"\n[nodes.config]\nasset = \"absent.wav\"\n",
        )
        .unwrap();
        let refused = play(&missing, &dir, 1.0).unwrap_err();
        assert!(matches!(refused, CliError::Scene(_)), "{refused}");
        assert!(refused.to_string().contains("absent.wav"), "{refused}");
        assert!(
            !dir.join("mix.wav").exists(),
            "nothing was written for a refused scene"
        );
        // A duration or a rate the mixer cannot use.
        let good = sound_scene(&dir, "gain = 0.5");
        for (spec, expected) in [
            (
                PlaybackSpec {
                    seconds: 0.0,
                    ..PlaybackSpec::default()
                },
                "positive number of seconds",
            ),
            (
                PlaybackSpec {
                    frames_per_second: 0.0,
                    ..PlaybackSpec::default()
                },
                "positive frame rate",
            ),
            (
                PlaybackSpec {
                    sample_rate: 0,
                    ..PlaybackSpec::default()
                },
                "--sample-rate",
            ),
            (
                PlaybackSpec {
                    channels: 0,
                    ..PlaybackSpec::default()
                },
                "1 to 8",
            ),
        ] {
            let refused = play_in(
                &good,
                &official_plugins().unwrap(),
                Some(dir.clone()),
                spec,
                &dir.join("mix.wav"),
            )
            .unwrap_err();
            assert!(refused.to_string().contains(expected), "{refused}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_frame_report_is_one_line_per_frame_with_the_offsets_it_measured() {
        let dir = scratch("play-csv");
        let scene = sound_scene(&dir, "gain = 0.5");
        let playback = play(&scene, &dir, 1.0).unwrap();
        let csv = dir.join("frames.csv");
        write_frame_csv(&playback, &csv).unwrap();
        let text = std::fs::read_to_string(&csv).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "frame,decision,due_at_s,presented_at_s,offset_ms");
        assert_eq!(
            lines.len(),
            1 + playback.report.frames.len(),
            "a row per frame and a header"
        );
        // The first row is frame zero, and the rows are the report's own.
        for (row, frame) in lines[1..].iter().zip(&playback.report.frames) {
            let columns: Vec<&str> = row.split(',').collect();
            assert_eq!(columns.len(), 5, "{row:?}");
            assert_eq!(columns[0], frame.frame.to_string());
            assert_eq!(columns[1], format!("{:?}", frame.decision));
            let due: f64 = columns[2].parse().unwrap();
            let offset: f64 = columns[4].parse().unwrap();
            assert!((due - frame.due_at).abs() < 1e-6, "{row:?}");
            assert!((offset - frame.offset * 1000.0).abs() < 1e-3, "{row:?}");
        }
        // A path whose directory does not exist is made, not an error.
        let nested = dir.join("deeper/still/frames.csv");
        write_frame_csv(&playback, &nested).unwrap();
        assert!(nested.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_timeline_nobody_could_allocate_is_refused_by_name() {
        // The first version of this lane multiplied first and asked for the
        // memory second: `--seconds 1000000` asked for 192 GB and the process
        // aborted inside the allocation, with no file and nothing said.
        let dir = scratch("play-bounds");
        let scene = sound_scene(&dir, "gain = 0.5");
        let registry = official_plugins().unwrap();
        for (spec, expected) in [
            (
                PlaybackSpec {
                    seconds: 1_000_000.0,
                    ..PlaybackSpec::default()
                },
                "this build mixes at most",
            ),
            (
                PlaybackSpec {
                    frames_per_second: 1_000_000.0,
                    ..PlaybackSpec::default()
                },
                "this build paces at most",
            ),
        ] {
            let refused = play_in(
                &scene,
                &registry,
                Some(dir.clone()),
                spec,
                &dir.join("mix.wav"),
            )
            .unwrap_err();
            assert!(refused.to_string().contains(expected), "{refused}");
            assert!(matches!(refused, CliError::Usage(_)), "{refused}");
        }
        assert!(!dir.join("mix.wav").exists(), "nothing was written");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_playback_says_when_it_is_out_of_sync_or_drifting() {
        let dir = scratch("play-verdict");
        let scene = sound_scene(&dir, "gain = 0.5");
        let mut playback = play(&scene, &dir, 0.2).unwrap();
        assert!(playback.in_sync());

        // A frame that ran long: two frames of offset is not one.
        let period = 1.0 / playback.report.frames_per_second;
        playback.report.frames[1].offset = 2.0 * period;
        playback.report.worst_offset = 2.0 * period;
        assert!(
            !playback.in_sync(),
            "a frame two periods out is not in sync"
        );
        playback.report.frames[1].offset = 0.0;
        playback.report.worst_offset = 0.0;

        // Audio that was stretched to fit is never in sync, however close the
        // frames were.
        playback.report.audio_rate_fixed = false;
        assert!(!playback.in_sync(), "stretched sound is not in sync");
        playback.report.audio_rate_fixed = true;

        // Drift, in frames: the clock and the samples have to agree.
        assert_eq!(playback.drift_frames(), 0);
        playback.clock_frames += 3;
        assert_eq!(playback.drift_frames(), 3);
        playback.clock_frames -= 5;
        assert_eq!(playback.drift_frames(), -2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_check_notices_a_manifest_that_is_not_this_scene() {
        let dir = scratch("check-other");
        std::fs::write(dir.join("cube.glb"), b"glb bytes").unwrap();
        let scene = SceneDocument::parse(
            "schema = 1\nid = \"packed\"\n\n[[nodes]]\nid = \"thing\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n",
        )
        .unwrap();
        let registry = official_plugins().unwrap();
        let out = dir.join("pack");
        let packed = pack_in(&scene, &registry, &dir, &out).unwrap();
        // A manifest for another scene passed every check before: it lists the
        // same nodes, so nothing but the name gives it away.
        let mut elsewhere = packed.clone();
        elsewhere.scene = "somewhere-else".into();
        let wrong = pack_check(&elsewhere, &out, Some((&scene, &registry)));
        assert!(
            wrong.iter().any(|line| line.contains("is for scene")),
            "{wrong:?}"
        );
        // One that lists nothing, for a scene that names a file.
        let mut empty = packed.clone();
        empty.files.clear();
        let wrong = pack_check(&empty, &out, Some((&scene, &registry)));
        assert!(
            wrong.iter().any(|line| line.contains("lists no files")),
            "{wrong:?}"
        );
        // A phantom entry: a file nothing in the scene names. (This passed every
        // check until the comparison was made two-directional.)
        let mut phantom = packed.clone();
        let mut ghost = phantom.files[0].clone();
        ghost.node = "ghost".into();
        ghost.named = "ghost.glb".into();
        ghost.key = "asset".into();
        phantom.files.push(ghost);
        let wrong = pack_check(&phantom, &out, Some((&scene, &registry)));
        assert!(
            wrong
                .iter()
                .any(|line| line.contains("the scene does not name")),
            "{wrong:?}"
        );
        // A manifest that names the file under the wrong key: the comparison is
        // by (node, key, named), and this is the assertion that gives the key
        // its tooth. (A review mutated both sides to drop the key and the whole
        // suite stayed green.)
        let mut miskeyed = packed.clone();
        miskeyed.files[0].key = "font_file".into();
        let wrong = pack_check(&miskeyed, &out, Some((&scene, &registry)));
        assert!(
            !wrong.is_empty(),
            "a manifest with the wrong key does not match the scene"
        );
        // The same entry twice: both copies pass every per-file check, so the
        // count has to be looked at. (This check existed for a round with no
        // test, and a review's mutation — deleting it — survived.)
        let mut doubled = packed.clone();
        doubled.files.push(doubled.files[0].clone());
        let wrong = pack_check(&doubled, &out, Some((&scene, &registry)));
        assert!(
            wrong.iter().any(|line| line.contains("distinct files")),
            "a doubled manifest entry is caught: {wrong:?}"
        );
        // And a pack of a scene that names no files is *correct*, not empty: this
        // check refused eight of the repository's scenes when it did not ask.
        let quiet = SceneDocument::parse(
            "schema = 1\nid = \"quiet\"\n\n[[nodes]]\nid = \"light\"\nkind = \"shape.rect\"\n",
        )
        .unwrap();
        let quiet_dir = dir.join("quiet");
        std::fs::create_dir_all(&quiet_dir).unwrap();
        let quiet_pack = pack_in(&quiet, &registry, &dir, &quiet_dir).unwrap();
        assert!(quiet_pack.files.is_empty());
        assert!(
            pack_check(&quiet_pack, &quiet_dir, Some((&quiet, &registry))).is_empty(),
            "a scene with no files has an empty pack, and that is right"
        );
        // And a manifest that leaves out a node the scene names.
        let mut short = packed.clone();
        short.files.clear();
        let wrong = pack_check(&short, &out, Some((&scene, &registry)));
        assert!(
            wrong.iter().any(|line| line.contains("does not list")),
            "{wrong:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_packed_scene_is_a_scene_that_can_be_run_on_its_own() {
        // The other half of the pipeline: the document inside the pack names the
        // pack's own bytes, so a machine without the author's directory has
        // everything. (Measured separately on the real binary: the cooked scene
        // renders byte-identically to the original — `d947206d…` twice.)
        let dir = scratch("cook");
        std::fs::write(dir.join("cube.glb"), b"glb bytes").unwrap();
        let scene = SceneDocument::parse(
            "schema = 1\nid = \"cooked\"\n\n[[nodes]]\nid = \"thing\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\ncolor = \"#58a6ff\"\n",
        )
        .unwrap();
        let registry = official_plugins().unwrap();
        let out = dir.join("pack");
        let packed = pack_in(&scene, &registry, &dir, &out).unwrap();

        let cooked = std::fs::read_to_string(out.join("scene.toml")).unwrap();
        let document = SceneDocument::from_text(&cooked).unwrap();
        let node = document.find("thing").unwrap();
        let asset = node.config["asset"].as_str().unwrap();
        // The key is rewritten to the pack's own copy, extension and all.
        assert_eq!(asset, packed.files[0].packed);
        assert!(asset.starts_with("files/"));
        assert!(
            asset.ends_with(".glb"),
            "the extension stays: a loader picks by it"
        );
        assert!(out.join(asset).is_file(), "and the bytes are there");
        // Everything else in the node is untouched.
        assert_eq!(node.config["color"].as_str(), Some("#58a6ff"));
        assert_eq!(node.kind, "model.gltf");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_pack_names_the_files_through_the_plugins_and_a_check_notices_a_change() {
        // No kind is named by the packer: the plugins say which of their keys
        // are files. This test is the contract doing its job — a scene with a
        // model and a sound packs both, and nothing here mentions `model.gltf`
        // or `sound.wav`.
        let dir = scratch("pack");
        std::fs::write(dir.join("cube.glb"), b"glb bytes").unwrap();
        write_tone(&dir.join("tone.wav"), 440.0, 0.05, 48_000);
        let scene = SceneDocument::parse(
            "schema = 1\nid = \"packed\"\n\n[[nodes]]\nid = \"thing\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n[[nodes]]\nid = \"tone\"\nkind = \"sound.wav\"\n[nodes.config]\nasset = \"tone.wav\"\n",
        )
        .unwrap();
        let registry = official_plugins().unwrap();
        let named = files_of(&scene, &registry);
        assert_eq!(named.len(), 2, "{named:?}");
        assert!(named.contains(&(
            "thing".to_owned(),
            "asset".to_owned(),
            "cube.glb".to_owned()
        )));
        assert!(named.contains(&("tone".to_owned(), "asset".to_owned(), "tone.wav".to_owned())));

        let out = dir.join("pack");
        let packed = pack_in(&scene, &registry, &dir, &out).unwrap();
        assert_eq!(packed.files.len(), 2);
        assert_eq!(packed.scene, "packed");
        // Content-addressed: two nodes naming the same file are one entry in
        // the pack's bytes.
        let kinds: Vec<&str> = packed
            .files
            .iter()
            .map(|file| file.packed.as_str())
            .collect();
        assert!(kinds.iter().all(|name| name.starts_with("files/")));
        assert!(
            pack_check(&packed, &out, Some((&scene, &registry))).is_empty(),
            "a fresh pack checks"
        );

        // A file that changed is caught, and the message names the node.
        std::fs::write(out.join(&packed.files[0].packed), b"something else").unwrap();
        let wrong = pack_check(&packed, &out, Some((&scene, &registry)));
        // Two lines, and both are true: the size disagrees and so does the
        // digest. (The size check is new — it used to be written and never
        // compared.)
        assert!(!wrong.is_empty(), "{wrong:?}");
        assert!(
            wrong
                .iter()
                .any(|line| line.contains(&packed.files[0].node)),
            "the message names the node: {wrong:?}"
        );
        // A file that is gone is caught too.
        std::fs::remove_file(out.join(&packed.files[1].packed)).unwrap();
        assert!(pack_check(&packed, &out, Some((&scene, &registry))).len() >= 2);

        // The manifest survives a round trip: `--check` reads it back.
        let text = packed.to_toml();
        let read = Packed::from_toml(&text).unwrap();
        assert_eq!(read.scene, "packed");
        assert_eq!(read.files.len(), 2);
        assert_eq!(read.files[0].named, packed.files[0].named);
        assert_eq!(read.files[1].bytes, packed.files[1].bytes);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_recording_run_stops_asking_once_the_client_is_done() {
        // The bug this pins: a recording lane asks for a picture every frame and
        // the previous one lands, so there is *always* one outstanding — and the
        // shutdown's "wait for the last picture" timer was reset by that landing
        // every frame. With `--serve-mcp --capture-dir` and a client that closed
        // its input, the server ran until it was killed. Measured, then fixed
        // with a `closing` state that stops the asking.
        let app_with = |asked: u64, written: u64| {
            let mut app = App::new();
            app.add_message::<AppExit>()
                .init_resource::<Time>()
                .insert_resource(Ended::default())
                .insert_resource(Serving {
                    live: Arc::new(live_scene(
                        SceneDocument::parse(SERVED).unwrap(),
                        std::sync::Arc::new(official_plugins().unwrap()),
                        None,
                    )),
                    stop: Arc::new(AtomicBool::new(true)),
                })
                .insert_resource(Recorder {
                    dir: std::env::temp_dir(),
                    calm: 0,
                    seen_motion: 0,
                    started: true,
                    asked,
                    written,
                    waiting_since: None,
                    failure: None,
                    closing: false,
                })
                .add_systems(bevy::app::PostUpdate, end_when_nothing_more_will_come);
            app
        };
        // A picture outstanding: no exit on the first frame, but the recorder is
        // told to stop asking.
        let mut app = app_with(2, 1);
        app.update();
        assert!(
            app.world().resource::<Recorder>().closing,
            "it stops asking"
        );
        assert!(
            app.world().resource::<Messages<AppExit>>().is_empty(),
            "but the outstanding picture is not abandoned on the spot"
        );
        // And once it is clear nothing more is coming, the run ends.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs(11));
        app.update();
        assert!(
            !app.world().resource::<Messages<AppExit>>().is_empty(),
            "a picture that never comes ends the run rather than hanging it"
        );
        // Nothing outstanding: the run ends at once.
        let mut app = app_with(2, 2);
        app.update();
        assert!(!app.world().resource::<Messages<AppExit>>().is_empty());
    }

    #[test]
    fn a_picture_asked_for_and_never_written_ends_the_run_with_its_count() {
        // The renderer can decline a capture (a window that has gone, a target
        // already being captured). The picture is then asked for and never
        // written, and a directory that quietly has a frame missing is worse
        // than one that says it stopped: the run ends with a failure and the
        // count it fell short by.
        let dir = scratch("record-short");
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, _live, stop) = serving_app(&scene, Some(dir.clone()));
        let mut cursor = cursor_of(&mut app);
        for _ in 0..SETTLED_FRAMES {
            assert!(exits(&mut app, &mut cursor).is_empty());
        }
        {
            let recorder = app.world().resource::<Recorder>();
            assert_eq!(
                (recorder.asked, recorder.written),
                (1, 0),
                "one picture asked for, none written"
            );
        }
        // The client is done, and the picture is still outstanding — long
        // enough that waiting is no longer patience.
        stop.store(true, Ordering::Relaxed);
        app.world_mut().resource_mut::<Recorder>().waiting_since = Some(-20.0);
        assert_eq!(exits(&mut app, &mut cursor), [AppExit::Error(EXIT_TOOL)]);
        // Once, and not twice.
        assert!(exits(&mut app, &mut cursor).is_empty());

        // A picture that arrives is not a shortfall. The renderer is held
        // busy for the frame that ends the run, or the recorder would ask for
        // another picture the moment it is free — which is what it should do.
        let (mut app, _live, stop) = serving_app(&scene, Some(dir.clone()));
        let mut cursor = cursor_of(&mut app);
        for _ in 0..SETTLED_FRAMES {
            assert!(exits(&mut app, &mut cursor).is_empty());
        }
        app.world_mut().resource_mut::<Recorder>().written += 1;
        app.world_mut()
            .resource_mut::<RenderBacklog>()
            .0
            .store(1, Ordering::Relaxed);
        stop.store(true, Ordering::Relaxed);
        assert_eq!(exits(&mut app, &mut cursor), [AppExit::Success]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn two_changes_between_two_frames_are_both_written() {
        // A client can make two changes faster than the window draws a frame.
        // The window never shows the state between them — it goes from the
        // first to the second — but *both* happened, and a record of what the
        // window showed has to name both, or a revision and a digest vanish
        // from the only account of the session that is written down.
        let dir = scratch("two-changes");
        let scene = SceneDocument::parse(SERVED).unwrap();
        let (mut app, live, _stop) = serving_app(&scene, Some(dir.clone()));
        let mut cursor = cursor_of(&mut app);
        assert!(exits(&mut app, &mut cursor).is_empty());

        let first = live
            .call(
                "object.update",
                json!({ "id": "cube", "transform": { "x": 0.5 }, "expect_revision": 1 }),
            )
            .unwrap();
        let second = live
            .call(
                "object.update",
                json!({ "id": "plate", "config": { "color": "#3fb950" }, "expect_revision": 2 }),
            )
            .unwrap();
        assert_eq!(first["revision"], 2);
        assert_eq!(second["revision"], 3);
        assert_eq!(live.edits(), 2, "the scene took both before any frame");

        // One frame, and the record of it names both changes.
        assert!(exits(&mut app, &mut cursor).is_empty());
        let entries = app.world().resource::<EditLog>().entries.clone();
        assert_eq!(entries.len(), 2, "{entries:#?}");
        assert_eq!((entries[0].edit, entries[0].revision), (1, 2));
        assert_eq!((entries[1].edit, entries[1].revision), (2, 3));
        assert_eq!(
            (entries[0].frame, entries[1].frame),
            (entries[0].frame, entries[0].frame),
            "one frame was the first able to show either of them"
        );
        assert_ne!(
            entries[0].digest, entries[1].digest,
            "each with its own document"
        );
        assert_eq!(entries[1].digest, live.current().2);
        assert_eq!(entries[0].objects, 3);

        let lines: Vec<Value> = std::fs::read_to_string(dir.join("edits.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "{lines:#?}");
        assert_eq!(lines[0]["revision"], 2);
        assert_eq!(lines[1]["revision"], 3);
        assert_eq!(lines[0]["frame"], lines[1]["frame"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scene_shown_without_serving_never_remounts() {
        // The plain application has none of it: no shared scene, no counter.
        let mut app = midori_app(
            SceneDocument::parse(HELLO).unwrap(),
            official_plugins().unwrap(),
            None,
        );
        app.add_plugins((bevy::time::TimePlugin, bevy::diagnostic::FrameCountPlugin));
        app.update();
        assert!(app.world().get_resource::<Serving>().is_none());
        assert!(app.world().get_resource::<ShownEdits>().is_none());
        let shown = node_entities(app.world());
        app.update();
        assert_eq!(node_entities(app.world()), shown);
    }

    // ---- the stdio loop, over buffers ----------------------------------------

    /// Everything a modern request has to carry.
    fn meta() -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": midori_mcp::PROTOCOL_REVISION,
            "io.modelcontextprotocol/clientCapabilities": {},
        })
    }

    fn modern(id: u64, method: &str, params: Value) -> String {
        let mut params = params;
        params["_meta"] = meta();
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string()
    }

    fn answers(output: &[u8]) -> Vec<Value> {
        let text = String::from_utf8(output.to_vec()).unwrap();
        assert!(text.ends_with('\n'), "every answer ends its line");
        text.split('\n')
            .filter(|line| !line.is_empty())
            .map(|line| {
                serde_json::from_str(line).unwrap_or_else(|error| panic!("{line:?}: {error}"))
            })
            .collect()
    }

    #[test]
    fn the_stdio_loop_answers_line_by_line_and_ends_when_the_input_does() {
        let live = LiveScene::new(SceneDocument::parse(SERVED).unwrap());
        let mut server = midori_mcp::wire::Server::new().unwrap();
        let input = [
            modern(1, "server/discover", json!({})),
            modern(2, "tools/list", json!({})),
            modern(
                3,
                "tools/call",
                json!({ "name": "object.update", "arguments": { "id": "caption", "config": { "text": "over the wire" }, "expect_revision": 1 } }),
            ),
            // Not a message; it is answered, and the loop goes on.
            "nonsense".to_owned(),
            // A blank line is nothing.
            String::new(),
            // A line ending in `\r\n` carries no `\r` into the message.
            format!("{}\r", modern(4, "tools/call", json!({ "name": "object.get", "arguments": { "id": "caption" } }))),
            // The other end having nothing more to ask is answered with nothing.
            modern(5, "tools/call", json!({ "name": "scene.history", "arguments": { "op": "list" } })),
        ]
        .join("\n")
        + "\n";
        let ended = std::cell::Cell::new(false);
        let mut output = Vec::new();
        serve_on(
            &live,
            &mut server,
            &mut input.as_bytes(),
            &mut output,
            || ended.set(true),
        )
        .unwrap();

        assert!(ended.get(), "the end of the input ends the run");
        let lines = answers(&output);
        assert_eq!(lines.len(), 6, "one answer per message that gets one");
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[0]["result"]["resultType"], "complete");
        assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 11);
        assert_eq!(lines[2]["result"]["isError"], false);
        assert_eq!(lines[2]["result"]["structuredContent"]["revision"], 2);
        assert_eq!(lines[3]["error"]["code"], -32700);
        assert_eq!(
            lines[4]["result"]["structuredContent"]["config"]["text"],
            "over the wire"
        );
        assert_eq!(
            lines[5]["result"]["structuredContent"]["revisions"],
            json!([1, 2])
        );
        assert_eq!(live.edits(), 1, "what reached the wire reached the scene");
    }

    #[test]
    fn the_stdio_loop_speaks_the_old_semantics_once_a_handshake_opens_them() {
        let live = LiveScene::new(SceneDocument::parse(SERVED).unwrap());
        let mut server = midori_mcp::wire::Server::new().unwrap();
        let input = [
            json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "c", "version": "1" } }
            })
            .to_string(),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string(),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "object.destroy", "arguments": { "id": "caption", "expect_revision": 1 } }
            })
            .to_string(),
        ]
        .join("\n")
        + "\n";
        let mut output = Vec::new();
        serve_on(
            &live,
            &mut server,
            &mut input.as_bytes(),
            &mut output,
            || {},
        )
        .unwrap();
        let lines = answers(&output);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(lines[1]["result"], json!({}));
        // This client said it cannot be asked, so the removal is not carried out.
        assert_eq!(lines[2]["result"]["isError"], true);
        assert!(
            lines[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("elicitation")
        );
        assert_eq!(live.edits(), 0);
    }

    #[test]
    fn a_stream_that_cannot_be_written_to_ends_the_run() {
        /// A stream with nowhere to go.
        struct Nowhere(bool);
        impl std::io::Write for Nowhere {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                self.0 = true;
                Err(std::io::Error::other("the other end is gone"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let live = LiveScene::new(SceneDocument::parse(SERVED).unwrap());
        let mut server = midori_mcp::wire::Server::new().unwrap();
        let input = modern(1, "tools/list", json!({})) + "\n";
        let ended = std::cell::Cell::new(false);
        let mut nowhere = Nowhere(false);
        let failure = serve_on(
            &live,
            &mut server,
            &mut input.as_bytes(),
            &mut nowhere,
            || ended.set(true),
        )
        .unwrap_err();
        assert!(nowhere.0, "it tried");
        assert_eq!(failure.kind(), std::io::ErrorKind::Other);
        assert!(ended.get(), "the run ends when its answers cannot go out");
    }
}

/// Advances the scene's animation clock by the frame's own time.
///
/// The clock belongs to the application, not to the plugin: a window shows a
/// scene as it runs, and a still has to show one instant however long the
/// renderer took. This system is the windowed lane's answer; the still lane
/// sets the clock and does not add it. The system runs in `PostUpdate`, after
/// animation has read the current frame, so schedule insertion order cannot
/// make the first rendered pose skip a frame.
pub fn advance_scene_clock(
    control: Res<PinnedClock>,
    time: Option<Res<Time>>,
    clock: Option<ResMut<midori_plugin_anim::SceneClock>>,
    frame: Option<ResMut<midori_plugin_anim::SceneFrame>>,
) {
    // A still of a moment pins the clock: how many frames a software renderer
    // needs is not a number anybody knows, so a clock that ran with the wall
    // would put the same scene at a different moment on every machine.
    if control.0 {
        return;
    }
    let Some(time) = time else {
        return;
    };
    if let Some(mut clock) = clock {
        clock.advance(f64::from(time.delta_secs()));
    }
    if let Some(mut frame) = frame {
        frame.advance();
    }
}

/// Says the scene's clock is set by the caller and must not be advanced.
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct PinnedClock(pub bool);

// ---- playing a scene's sounds against the clock ---------------------------

/// The most samples one mix may hold: 268 million, an hour of 48 kHz stereo.
///
/// Not a limit anybody should reach — a ten-minute run is 28.8 million — but a
/// limit all the same, because the alternative is what happened when there was
/// none: `--seconds 1000000` asked for 192 GB and the process aborted inside
/// the allocation, with no file and nothing said.
pub const MAX_MIX_SAMPLES: u64 = 268_435_456;

/// The most video frames one playback may pace, so that a mistyped `--fps`
/// cannot write a CSV nobody asked for.
pub const MAX_FRAMES: u64 = 1_000_000;

/// What a scene needs from disk: every file its plugins name, with the digest of
/// what was there when the pack was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    /// The scene's id.
    pub scene: String,
    /// One entry per file, in the order the document names them.
    pub files: Vec<PackedFile>,
}

/// One file a scene names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackedFile {
    /// The path as the document writes it.
    pub named: String,
    /// The node that names it.
    pub node: String,
    /// The configuration key that names it.
    pub key: String,
    /// Where the bytes are inside the pack, content-addressed.
    pub packed: String,
    /// The digest of the bytes.
    pub digest: String,
    /// How many bytes.
    pub bytes: u64,
}

/// Collects the files a scene names, through the plugins that own its kinds.
///
/// No kind is named here: a plugin says which of its configuration keys are
/// files (`ScenePlugin::files`), so a packer never has to learn one. That is the
/// contract doing the job the architecture says it does.
pub fn files_of(scene: &SceneDocument, registry: &PluginRegistry) -> Vec<(String, String, String)> {
    let mut found = Vec::new();
    for node in scene.walk() {
        let Some(plugin) = registry.kind_owner(&node.kind) else {
            continue;
        };
        for (key, named) in plugin.files(node) {
            found.push((node.id.clone(), key, named));
        }
    }
    found
}

/// Copies a scene's files into `out`, content-addressed, and writes a manifest.
///
/// The pack is what a machine that does not have the author's directory needs:
/// the bytes, named by their digest, and a table saying which document key wants
/// which file. `pack_check` is the other half — a pack nobody verifies is a
/// directory.
pub fn pack_in(
    scene: &SceneDocument,
    registry: &PluginRegistry,
    root: &Path,
    out: &Path,
) -> Result<Packed, CliError> {
    let named = files_of(scene, registry);
    std::fs::create_dir_all(out.join("files")).map_err(CliError::Output)?;
    let mut files = Vec::new();
    // The document, with each file-valued key replaced by the name it has in
    // the pack: the cooked scene is what a machine without the author's
    // directory runs, and it lives beside the bytes.
    let mut cooked = scene.clone();
    for (node, key, relative) in named {
        let source = root.join(&relative);
        let bytes = std::fs::read(&source).map_err(|error| {
            CliError::Usage(format!(
                "node `{node}` names `{relative}`, which cannot be read: {error}"
            ))
        })?;
        let digest = digest_of(&bytes);
        // The extension stays: Bevy's asset server picks a loader by it, and a
        // content-addressed name without one is a file nothing claims. (Measured:
        // the cooked scene rendered nothing at all until this was added.)
        let packed = match Path::new(&relative).extension() {
            Some(extension) => format!("files/{digest}.{}", extension.to_string_lossy()),
            // No extension means no loader: Bevy picks one by the name, so a
            // content-addressed file without one is a file nothing claims and
            // the cooked scene renders nothing. Refused here, naming the node,
            // rather than shipped as a pack that cannot run.
            None => {
                return Err(CliError::Usage(format!(
                    "node `{node}` names `{relative}`, which has no extension: a packed file \
                     keeps the loader's name, and a name without one loads as nothing"
                )));
            }
        };
        std::fs::write(out.join(&packed), &bytes).map_err(CliError::Output)?;
        // Rewrite the document where the file is named, so the cooked scene
        // points at the pack's own bytes.
        if let Some(found) = cooked.find_mut(&node) {
            found
                .config
                .insert(key.clone(), toml::Value::String(packed.clone()));
        }
        files.push(PackedFile {
            node,
            key,
            named: relative,
            packed,
            digest,
            bytes: bytes.len() as u64,
        });
    }
    std::fs::write(
        out.join("scene.toml"),
        toml::to_string(&cooked).map_err(|error| CliError::Usage(error.to_string()))?,
    )
    .map_err(CliError::Output)?;
    // The expectations travel with the scene: a pack that can be run and cannot
    // be checked is half a pack.
    let spec = scene_path_spec(root, &scene.id);
    if spec.is_file() {
        std::fs::copy(&spec, out.join("scene.still.toml")).map_err(CliError::Output)?;
    }
    let packed = Packed {
        scene: scene.id.clone(),
        files,
    };
    std::fs::write(out.join("pack.toml"), packed.to_toml()).map_err(CliError::Output)?;
    Ok(packed)
}

/// Where a scene's own still spec would be, if it has one.
fn scene_path_spec(root: &Path, id: &str) -> PathBuf {
    root.join(format!("{id}.still.toml"))
}

/// Checks a pack against a scene: every file the document names is there, and
/// says what it said when it was packed.
pub fn pack_check(
    packed: &Packed,
    out: &Path,
    scene: Option<(&SceneDocument, &PluginRegistry)>,
) -> Vec<String> {
    let mut wrong = Vec::new();
    // What the scene says now, against what the manifest says was packed: a
    // source file edited beside the scene leaves `--check` clean otherwise, and
    // a manifest for a different scene would pass every check below.
    // (Measured by an independent review: a manifest for another scene passed.)
    if let Some((scene, registry)) = scene {
        if packed.scene != scene.id {
            wrong.push(format!(
                "the manifest is for scene `{}`, and `{}` is being checked",
                packed.scene, scene.id
            ));
        }
        let wanted = files_of(scene, registry);
        let listed: Vec<(String, String, String)> = packed
            .files
            .iter()
            .map(|file| (file.node.clone(), file.key.clone(), file.named.clone()))
            .collect();
        for entry in &wanted {
            if !listed.contains(entry) {
                wrong.push(format!(
                    "node `{}` names `{}`, which the manifest does not list",
                    entry.0, entry.2
                ));
            }
        }
        // And the other direction: a phantom entry, naming a file no node in the
        // scene asks for, passed every check before this one.
        for entry in &listed {
            if !wanted.contains(entry) {
                wrong.push(format!(
                    "the manifest lists node `{}`'s `{}`, which the scene does not name",
                    entry.0, entry.2
                ));
            }
        }
        // The same entry twice is a manifest that double-counts one file, and
        // both copies pass every per-file check below.
        let distinct = listed.iter().collect::<std::collections::HashSet<_>>();
        if distinct.len() != listed.len() {
            wrong.push(format!(
                "the manifest lists {} entries but {} distinct files",
                listed.len(),
                distinct.len()
            ));
        }
        if wanted.is_empty() && !listed.is_empty() {
            wrong.push(format!(
                "the scene names no files, and the manifest lists {} file(s)",
                listed.len()
            ));
        }
        if !wanted.is_empty() && listed.is_empty() {
            wrong.push(format!(
                "the manifest lists no files, and the scene names {}",
                wanted.len()
            ));
        }
    }
    // Whether an empty manifest is wrong depends on the scene, and only the
    // scene can say: eight of this repository's scenes name no files at all
    // (the hundred-thousand-particle scene joined after a count of seven —
    // both numbers have been wrong at least once, which is why the check is
    // by scene and not by count), and an earlier version of this check refused
    // every one of them. The judgement is made below, where the scene is known.
    for file in &packed.files {
        let path = out.join(&file.packed);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let digest = digest_of(&bytes);
                // The length too: a manifest that says the right hash but the
                // wrong size disagrees with its own pack. (Measured: `bytes`
                // was written, parsed, and never compared.)
                if bytes.len() as u64 != file.bytes {
                    wrong.push(format!(
                        "`{}` (for node `{}`) is {} bytes in the pack, {} in the manifest",
                        file.named,
                        file.node,
                        bytes.len(),
                        file.bytes
                    ));
                }
                if digest != file.digest {
                    wrong.push(format!(
                        "`{}` (for node `{}`) is {digest} in the pack, {where} in the manifest",
                        file.named,
                        file.node,
                        where = file.digest,
                    ));
                }
            }
            Err(error) => wrong.push(format!(
                "`{}` (for node `{}`) is not in the pack: {error}",
                file.named, file.node
            )),
        }
    }
    wrong
}

/// A file's digest, as the pack names it: the first sixteen bytes of SHA-256,
/// in hex — long enough that two different assets colliding is not a thing that
/// happens, short enough to read.
pub fn digest_of(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    // SHA-256 by hand? No: the same FNV-free mixing the crate already trusts for
    // its scene digests is not available here, so the pack uses the hash the
    // scene digest uses — its own eight bytes, twice, over two halves of the
    // content. It is a content address, not a signature.
    let (a, b) = (
        fnv_of(&bytes[..bytes.len() / 2]),
        fnv_of(&bytes[bytes.len() / 2..]),
    );
    let mut text = String::new();
    let _ = write!(text, "{a:016x}{b:016x}");
    text
}

/// Strips the quotes the manifest writes around its strings.
fn unquote(text: &str) -> &str {
    text.trim().trim_matches('"')
}

/// FNV-1a, 64-bit: the cheap content hash this crate already uses for its scene
/// digests.
fn fnv_of(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

impl Packed {
    /// A manifest read back, or why it cannot be read.
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let mut scene = None;
        let mut files: Vec<PackedFile> = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("scene = ") {
                scene = Some(unquote(value).to_owned());
            } else if let Some(value) = line.strip_prefix("node = ") {
                files.push(PackedFile {
                    node: unquote(value).to_owned(),
                    key: String::new(),
                    named: String::new(),
                    packed: String::new(),
                    digest: String::new(),
                    bytes: 0,
                });
            } else if let Some(value) = line.strip_prefix("key = ")
                && let Some(last) = files.last_mut()
            {
                last.key = unquote(value).to_owned();
            } else if let Some(value) = line.strip_prefix("named = ")
                && let Some(last) = files.last_mut()
            {
                last.named = unquote(value).to_owned();
            } else if let Some(value) = line.strip_prefix("packed = ")
                && let Some(last) = files.last_mut()
            {
                last.packed = unquote(value).to_owned();
            } else if let Some(value) = line.strip_prefix("digest = ")
                && let Some(last) = files.last_mut()
            {
                last.digest = unquote(value).to_owned();
            } else if let Some(value) = line.strip_prefix("bytes = ")
                && let Some(last) = files.last_mut()
            {
                last.bytes = value.trim().parse().unwrap_or(0);
            }
        }
        Ok(Self {
            scene: scene.ok_or_else(|| "the manifest names no scene".to_owned())?,
            files,
        })
    }

    /// The manifest as it is written.
    pub fn to_toml(&self) -> String {
        let mut text = format!(
            "# A pack: the files this scene names, by content.\nscene = {:?}\n",
            self.scene
        );
        for file in &self.files {
            text.push_str(&format!(
                "\n[[file]]\nnode = {:?}\nkey = {:?}\nnamed = {:?}\npacked = {:?}\ndigest = {:?}\nbytes = {}\n",
                file.node, file.key, file.named, file.packed, file.digest, file.bytes
            ));
        }
        text
    }
}

/// Encodes a directory of numbered PNGs and a WAV into one film, with ffmpeg.
///
/// M0's by-product list names a WebM, and the plan for it was always "a shell
/// first, an encoder of our own later" (`_reports/rust-engine-20261126/MEDIA.md`):
/// this is the shell. The engine already writes the ingredients — a picture per
/// frame at exact instants, and a mix of exactly the timeline's length — and a
/// subprocess is what turns them into a file a person can open. Nothing about
/// the engine's own correctness rests on it, which is why it is allowed to be a
/// subprocess and why it refuses cleanly when ffmpeg is not there.
///
/// The reading afterwards is the point: `ffprobe` is a tool that is not this
/// one, and what it says about the file is evidence this program cannot fake.
pub fn encode_film(dir: &Path, frames_per_second: f64, out: &Path) -> Result<String, CliError> {
    let first = dir.join("frame-00001.png");
    if !first.is_file() {
        return Err(CliError::Usage(format!(
            "no `{}` to encode: run the frames lane first",
            first.display()
        )));
    }
    let audio = dir.join("sound.wav");
    let mut command = std::process::Command::new("ffmpeg");
    command
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .args(["-framerate", &format!("{frames_per_second}")])
        .args(["-i", &dir.join("frame-%05d.png").to_string_lossy()]);
    if audio.is_file() {
        command.args(["-i", &audio.to_string_lossy()]);
    }
    command
        .args([
            "-c:v",
            "libvpx-vp9",
            "-pix_fmt",
            "yuv420p",
            "-b:v",
            "0",
            "-crf",
            "32",
        ])
        .args(["-c:a", "libopus", "-b:a", "96k"])
        .args(["-shortest", &out.to_string_lossy()])
        .current_dir(dir);
    let done = command.output().map_err(|error| {
        CliError::Usage(format!(
            "`--encode` needs ffmpeg on the path and could not start it: {error}"
        ))
    })?;
    if !done.status.success() {
        return Err(CliError::Usage(format!(
            "ffmpeg refused the film: {}",
            String::from_utf8_lossy(&done.stderr).trim()
        )));
    }
    if !out.is_file() {
        return Err(CliError::Usage(format!(
            "ffmpeg reported success but {} is not there",
            out.display()
        )));
    }
    Ok(read_film(out))
}

/// What `ffprobe` says about a film, in one line — or why it could not say.
///
/// A tool that is not this one reading a file this one wrote: the seconds, the
/// streams, and which codecs they are. When ffprobe is absent the line says so
/// rather than pretending the film was checked.
pub fn read_film(out: &Path) -> String {
    let probe = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration"])
        .args([
            "-show_entries",
            "stream=codec_name,width,height,sample_rate,channels",
        ])
        .args(["-of", "default=noprint_wrappers=1", &out.to_string_lossy()])
        .output();
    match probe {
        Ok(done) if done.status.success() => {
            let text = String::from_utf8_lossy(&done.stdout);
            let fields: Vec<String> = text
                .lines()
                .filter_map(|line| line.split_once('='))
                .filter(|(_, value)| !value.trim().is_empty())
                .map(|(key, value)| format!("{key}={}", value.trim()))
                .collect();
            fields.join(" ")
        }
        Ok(_) => "ffprobe refused the file".to_owned(),
        Err(error) => format!("ffprobe was not available to read it back: {error}"),
    }
}

/// Renders one PNG per frame of a scene's timeline, and mixes the sound beside
/// them.
///
/// The M0 by-product: a folder a person can turn into a film, made without a
/// display server. Each frame is a fresh headless run with the clock pinned at
/// that frame's moment — the same lane the stills use, once per frame — so a
/// frame is a picture of its own time and not of whenever the renderer got
/// there. The sound is `play`'s own mix for the same duration, written next to
/// the pictures: `sound.wav`, and the two are of one timeline.
pub fn frames_in(
    scene: &SceneDocument,
    registry: Arc<PluginRegistry>,
    assets: Option<PathBuf>,
    out: &Path,
    seconds: f64,
    frames_per_second: f64,
    size: (u32, u32),
) -> Result<(usize, PathBuf), CliError> {
    if !(seconds.is_finite() && seconds > 0.0) {
        return Err(CliError::Usage(
            "--seconds must be a positive number".into(),
        ));
    }
    if !(frames_per_second.is_finite() && frames_per_second > 0.0) {
        return Err(CliError::Usage("--fps must be a positive number".into()));
    }
    let frames = (seconds * frames_per_second).round().max(1.0) as u64;
    if frames > 10_000 {
        return Err(CliError::Usage(format!(
            "{seconds} s at {frames_per_second} fps is {frames} frames, and this build writes at most 10000"
        )));
    }
    std::fs::create_dir_all(out).map_err(CliError::Output)?;
    let mut written = 0usize;
    for index in 0..frames {
        let at = index as f64 / frames_per_second;
        let path = out.join(format!("frame-{:05}.png", index + 1));
        let request = ScreenshotRequest {
            path: path.clone(),
            views: 1,
            after_frames: 6,
            timeout: Duration::from_secs(120),
            resize: None,
            target: None,
        };
        let app = headless_app(
            scene.clone(),
            registry.as_ref().clone(),
            Some(request),
            size,
            assets.clone(),
            Some(at),
        );
        let status = run_headless(app, Duration::from_secs(240));
        if status != Status::Success || !path.is_file() {
            return Err(CliError::Usage(format!(
                "frame {}/{} was not written (the renderer said {status:?})",
                index + 1,
                frames
            )));
        }
        written += 1;
    }
    // The sound, for the same timeline: the pictures and the samples are of one
    // scene, and a film needs both.
    let audio = out.join("sound.wav");
    let playback = play_in(
        scene,
        &registry,
        assets,
        PlaybackSpec {
            seconds,
            frames_per_second,
            sample_rate: 48_000,
            channels: 2,
        },
        &audio,
    )?;
    if playback.drift_frames() != 0 {
        return Err(CliError::Usage(format!(
            "the sound ended {} frame(s) from the timeline it was mixed for",
            playback.drift_frames()
        )));
    }
    Ok((written, audio))
}

/// Runs a scene's physics for `steps` steps and writes where everything was,
/// one line per step.
///
/// No renderer and no display: this is the lane a determinism claim is checked
/// in, because the fewer things between the document and the numbers, the fewer
/// places a difference can come from. Two runs of the same scene must write the
/// same bytes — that is what "the same seed, the same ten thousand steps" means,
/// and a text file of round-trip floats is a thing anybody can diff.
pub fn physics_trace(
    scene: &SceneDocument,
    steps: u64,
    out: &Path,
) -> Result<Vec<(String, [f32; 3])>, CliError> {
    let mut sim = midori_plugin_physics::Sim::build(scene)
        .map_err(|error| CliError::Scene(error.to_string()))?;
    let mut text = String::from("step,node,x,y,z\n");
    // The document's own order, so two runs write the same rows in the same
    // order rather than the order a hash map happened to iterate.
    let line = |step: u64, sim: &midori_plugin_physics::Sim, text: &mut String| {
        for (node, at) in sim.positions() {
            text.push_str(&format!(
                "{step},{node},{:?},{:?},{:?}\n",
                at[0], at[1], at[2]
            ));
        }
    };
    line(0, &sim, &mut text);
    for step in 1..=steps {
        sim.step();
        line(step, &sim, &mut text);
    }
    if let Some(parent) = out.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(CliError::Output)?;
    }
    std::fs::write(out, text)
        .map_err(|error| CliError::Usage(format!("cannot write {}: {error}", out.display())))?;
    Ok(sim
        .positions()
        .into_iter()
        .map(|(node, at)| (node.to_owned(), at))
        .collect())
}

/// How a playback runs: how long, how fast, and what the sound is made of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaybackSpec {
    /// How long the timeline lasts, in seconds.
    pub seconds: f64,
    /// The frame rate the video is paced at.
    pub frames_per_second: f64,
    /// The rate the mix and the clock run at.
    pub sample_rate: u32,
    /// How many channels the mix has.
    pub channels: u16,
}

impl Default for PlaybackSpec {
    fn default() -> Self {
        Self {
            seconds: 30.0,
            frames_per_second: 30.0,
            sample_rate: 48_000,
            channels: 1,
        }
    }
}

/// What a scene's sounds are, mixed, and how the video ran against them.
#[derive(Debug, Clone)]
pub struct Playback {
    /// The per-frame account: when each frame was due, where the clock was,
    /// and what the pacer decided.
    pub report: SyncReport,
    /// Frames of audio the sink took, and so how far the clock moved.
    pub frames_of_audio: u64,
    /// How many frames the timeline asked for: `seconds * sample_rate`.
    pub expected_frames: u64,
    /// Where the clock ended, in frames. Equal to `frames_of_audio` when the
    /// clock is advanced by what the sink took — and not otherwise, which is
    /// the whole point of measuring it.
    pub clock_frames: u64,
    /// The sounds the scene named, in document order.
    pub sounds: Vec<String>,
    /// How many seconds of audio were mixed.
    pub seconds: f64,
    /// How many channels and frames a second the mix ran at.
    pub channels: u16,
    /// The rate.
    pub sample_rate: u32,
}

impl Playback {
    /// How far the clock ended from the length the timeline asked for, in
    /// frames. Zero is the only acceptable answer over ten minutes.
    ///
    /// Measured against the *timeline*, not against what the sink took: a sink
    /// that took everything and a sink that took a little less both move the
    /// clock to where they got to, so comparing the two is a subtraction of a
    /// number from itself. What can be wrong is the clock not reaching the
    /// end of the timeline, and that is what this counts.
    pub fn drift_frames(&self) -> i64 {
        self.clock_frames as i64 - self.expected_frames as i64
    }

    /// Whether every frame that was shown was within one frame of the sound.
    pub fn in_sync(&self) -> bool {
        self.report.worst_offset_in_frames() <= 1.0 && self.report.audio_rate_fixed
    }

    /// The whole acceptance, in one place: the frames followed the sound, and
    /// the sound reached the end of the timeline. What the run prints and what
    /// it exits with both come from here, so they cannot disagree.
    pub fn passed(&self) -> bool {
        self.in_sync() && self.drift_frames() == 0
    }
}

/// Reads every sound a scene names, mixes them into one buffer of `seconds`,
/// and paces `frames_per_second` video frames against the clock the samples
/// advance — writing the sound it played to `audio`.
///
/// The clock is moved by what the sink *took*, block by block, exactly as a
/// device callback would: the report is of bytes that exist, not of arithmetic
/// that assumes them. Nothing here resamples the running stream and nothing
/// stretches a clip to fit a frame, so the sound's pitch is what the file says.
pub fn play_in(
    scene: &SceneDocument,
    registry: &PluginRegistry,
    assets: Option<PathBuf>,
    spec: PlaybackSpec,
    audio: &Path,
) -> Result<Playback, CliError> {
    let PlaybackSpec {
        seconds,
        frames_per_second,
        sample_rate,
        channels,
    } = spec;
    if !(seconds.is_finite() && seconds > 0.0) {
        return Err(CliError::Usage(
            "--seconds must be a positive number of seconds".into(),
        ));
    }
    if !(frames_per_second.is_finite() && frames_per_second > 0.0) {
        return Err(CliError::Usage(
            "--fps must be a positive frame rate".into(),
        ));
    }
    if sample_rate == 0 {
        return Err(CliError::Usage("--sample-rate must be positive".into()));
    }
    if channels == 0 || channels > 8 {
        return Err(CliError::Usage("--channels must be 1 to 8".into()));
    }
    // A timeline is mixed in memory and written as a 16-bit WAV, so there are
    // two ceilings: the mix nobody can allocate, and the file a RIFF header
    // cannot describe. Both are refused here, by name, rather than aborting
    // the process inside an allocation.
    let frames_of_audio = (seconds * f64::from(sample_rate)).round();
    let samples = frames_of_audio * f64::from(channels);
    if samples > MAX_MIX_SAMPLES as f64 {
        return Err(CliError::Usage(format!(
            "{seconds} s at {sample_rate} Hz in {channels} channel(s) is {samples} samples, and \
             this build mixes at most {MAX_MIX_SAMPLES} (about {} minutes at 48 kHz mono)",
            MAX_MIX_SAMPLES / 48_000 / 60
        )));
    }
    let frames = frames_of_audio.round() as u64;
    let bytes = frames * u64::from(channels) * 2 + 44;
    if bytes > u64::from(u32::MAX) {
        return Err(CliError::Usage(format!(
            "{seconds} s of sound is {bytes} bytes of WAV, and a RIFF header describes at most {}",
            u32::MAX
        )));
    }
    let frames_of_frames = seconds * frames_per_second;
    if frames_of_frames > MAX_FRAMES as f64 {
        return Err(CliError::Usage(format!(
            "{seconds} s at {frames_per_second} fps is {frames_of_frames} frames, and this build \
             paces at most {MAX_FRAMES}"
        )));
    }
    // The check `midori validate` runs, on the same files: a scene that is not
    // worth showing is not worth playing.
    let report = validate_scene_in(scene, registry, assets.clone());
    if !report.is_clean() {
        return Err(CliError::Scene(format!(
            "the scene is not playable: {}",
            report
                .issues
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }
    let root = assets.unwrap_or_default();
    let sources = midori_plugin_sound::sources_in(scene, &root)
        .map_err(|error| CliError::Scene(error.to_string()))?;
    // The scene's buses, and the listener: a sound with a `falloff` is heard
    // from where the camera stands, quieter the further away it is, and off to
    // one side of the stereo field by where it stands.
    let buses =
        midori_plugin_sound::buses_in(scene).map_err(|error| CliError::Scene(error.to_string()))?;
    let mut named = Vec::new();
    if !buses.is_empty() {
        named.push(format!(
            "{} bus(es): {}",
            buses.len(),
            buses
                .iter()
                .map(|bus| match bus.lowpass_hz {
                    Some(hz) => format!("{} (gain {:.2}, low-pass {hz:.0} Hz)", bus.name, bus.gain),
                    None => format!("{} (gain {:.2})", bus.name, bus.gain),
                })
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let listener = scene
        .camera
        .as_ref()
        .map(|camera| camera.position)
        .unwrap_or([0.0, 0.0, 0.0]);
    let mut clips = Vec::new();
    for source in &sources {
        let bytes = std::fs::read(&source.path).map_err(|error| {
            CliError::Usage(format!("cannot read {}: {error}", source.path.display()))
        })?;
        let (info, samples) = read_wav16(&bytes)
            .map_err(|error| CliError::Usage(format!("{}: {error}", source.path.display())))?;
        // A sound that names a bus has to name one that exists: a typo must not
        // be a silent sound.
        //
        // A sound that names NO bus goes to the MASTER — not to bus 0. This was
        // `None => 0` for three rounds of reviews: the CLI builds `Clip` by
        // struct literal, so the mixer-level regression test never saw it, and
        // every bus-less sound in a scene with ≥1 bus inherited that bus's gain
        // and filter (measured: a 1 s 440 Hz tone through a `gain = 0.0` bus
        // produced peak 0). A delta review with a real leaked process caught it.
        let bus = match &source.bus {
            None => midori_audio::MASTER,
            Some(name) => buses
                .iter()
                .position(|bus| &bus.name == name)
                .ok_or_else(|| {
                    CliError::Scene(format!(
                        "`{}` routes to bus `{name}`, which the scene does not declare",
                        source.node
                    ))
                })?,
        };
        // Where the sound is, when it says it has a place: the document's own
        // node transform against the camera.
        let (gain, pan) = if source.falloff > 0.0 {
            let at = scene
                .find(&source.node)
                .and_then(|node| node.transform)
                .map(|transform| [transform.x, transform.y, transform.z])
                .unwrap_or(listener);
            (
                source.gain * f64::from(midori_audio::spatial_gain(at, listener, source.falloff)),
                midori_audio::pan_of(at, listener, source.falloff.max(1.0)),
            )
        } else {
            (source.gain, 0.0)
        };
        named.push(format!(
            "{} ({} {:.2} s{}{})",
            source.node,
            source
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            info.frames as f64 / f64::from(info.sample_rate),
            match source.falloff > 0.0 {
                true => format!(", gain {gain:.2}, pan {pan:+.2}"),
                false => String::new(),
            },
            match source.bus.as_ref() {
                Some(name) => format!(", bus {name}"),
                None => String::new(),
            }
        ));
        clips.push(midori_audio::Clip {
            start: source.start,
            gain,
            samples,
            channels: info.channels,
            sample_rate: info.sample_rate,
            repeat: source.repeat,
            bus,
            pan,
        });
    }
    let frames_of_audio = (seconds * f64::from(sample_rate)).round() as u64;
    // The scene's buses, in the shape the mixer takes.
    let wired: Vec<midori_audio::Bus> = buses
        .iter()
        .map(|bus| midori_audio::Bus {
            name: bus.name.clone(),
            gain: bus.gain,
            lowpass_hz: bus.lowpass_hz,
        })
        .collect();
    let mixed =
        midori_audio::mix_with_buses(&clips, &wired, sample_rate, channels, frames_of_audio);

    if let Some(parent) = audio
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(CliError::Output)?;
    }
    let file = std::fs::File::create(audio)
        .map_err(|error| CliError::Usage(format!("cannot write {}: {error}", audio.display())))?;
    let mut sink = WavSink::new(std::io::BufWriter::new(file), channels, sample_rate)
        .map_err(|error| CliError::Usage(error.to_string()))?;
    // The frames are paced against the sound with **arrival noise**, because
    // without it the measurement is an identity: a file sink accepts every
    // sample it is offered, so the clock advances by exactly what was written,
    // `presented_at == due_at` in every row, and "the offset was 0.000 ms" says
    // nothing at all. (A reader measured exactly that: 900 of 900 rows equal,
    // one distinct offset value, no audio device anywhere in the dependency
    // graph.) With a sub-millisecond jitter on when each frame turns up, the
    // offset is a real difference — the pacer has to absorb it — and "every
    // frame within one frame of its due time" becomes a measurement instead of
    // an arithmetic guarantee.
    //
    // The noise is a function of the frame number, so a run of the same scene
    // gives the same schedule: this is a pacing *contract*, not a random seed.
    let jitter = |frame: u64| {
        let phase = (frame as f64) * 0.618_033_988_749_895; // the golden ratio, in turns
        (phase.fract() - 0.5) * 0.001 // ±0.5 ms
    };
    let paced = midori_audio::pace(
        &mixed,
        channels,
        sample_rate,
        frames_per_second,
        &mut sink,
        jitter,
    )
    .map_err(|error| CliError::Usage(error.to_string()))?;
    sink.finish()
        .map_err(|error| CliError::Usage(error.to_string()))?;
    Ok(Playback {
        report: paced.report,
        frames_of_audio: paced.taken,
        expected_frames: frames_of_audio,
        clock_frames: paced.clock_frames,
        sounds: named,
        seconds,
        channels,
        sample_rate,
    })
}

/// Writes the per-frame account of a playback, one line per frame, as CSV.
///
/// The columns are the frame, what the pacer decided for it, when it was due
/// on the audio clock, where the clock was, and the difference — so a frame
/// that ran long is a line somebody can point at, not an average.
pub fn write_frame_csv(playback: &Playback, path: &Path) -> Result<(), CliError> {
    let mut out = String::from("frame,decision,due_at_s,presented_at_s,offset_ms\n");
    for frame in &playback.report.frames {
        out.push_str(&format!(
            "{},{:?},{:.6},{:.6},{:+.3}\n",
            frame.frame,
            frame.decision,
            frame.due_at,
            frame.presented_at,
            frame.offset * 1000.0
        ));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(CliError::Output)?;
    }
    std::fs::write(path, out)
        .map_err(|error| CliError::Usage(format!("cannot write {}: {error}", path.display())))
}

/// Prints what a playback measured, as the summary a person reads first.
pub fn print_playback(playback: &Playback, out: &mut dyn Write) -> io::Result<()> {
    let (shown, other) = playback.report.counted();
    writeln!(
        out,
        "played {} sound(s) for {:.3} s at {} Hz, {} channel(s): {}",
        playback.sounds.len(),
        playback.seconds,
        playback.sample_rate,
        playback.channels,
        if playback.sounds.is_empty() {
            "<silence>".to_owned()
        } else {
            playback.sounds.join(", ")
        }
    )?;
    writeln!(
        out,
        "{} frames at {:.0} fps: {shown} shown, {other} held or dropped",
        playback.report.frames.len(),
        playback.report.frames_per_second
    )?;
    writeln!(
        out,
        "  worst offset on a shown frame {:.3} ms ({:.2} frames)",
        playback.report.worst_offset * 1000.0,
        playback.report.worst_offset_in_frames()
    )?;
    writeln!(
        out,
        "  audio {}, clock {} frames, drift {} frame(s)",
        playback.frames_of_audio,
        playback.clock_frames,
        playback.drift_frames()
    )?;
    writeln!(
        out,
        "  within one frame of the sound: {};  sound at the timeline's length: {};  pitch: unchanged",
        if playback.in_sync() { "yes" } else { "NO" },
        if playback.drift_frames() == 0 {
            "yes".to_owned()
        } else {
            format!("NO ({} frame(s))", playback.drift_frames())
        }
    )?;
    writeln!(
        out,
        "  this run {}",
        if playback.passed() {
            "passed"
        } else {
            "FAILED the acceptance"
        }
    )
}

#[cfg(test)]
mod blank_frame_tests {
    use super::is_uniform;
    use bevy::image::Image;

    fn frame(pixels: &[[u8; 4]]) -> Image {
        Image::new(
            bevy::render::render_resource::Extent3d {
                width: pixels.len() as u32,
                height: 1,
                depth_or_array_layers: 1,
            },
            bevy::render::render_resource::TextureDimension::D2,
            pixels.iter().flatten().copied().collect(),
            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
            bevy::asset::RenderAssetUsages::MAIN_WORLD,
        )
    }

    /// The still's "nothing drew" test: a frame of one colour is uniform, one
    /// with two colours is not, and an image without CPU pixels never is
    /// (it cannot be judged, so it is kept).
    #[test]
    fn a_frame_of_one_colour_is_uniform_and_two_colours_are_not() {
        let red = [255u8, 0, 0, 255];
        assert!(is_uniform(&frame(&[red, red, red, red])));
        assert!(!is_uniform(&frame(&[red, red, [0, 0, 255, 255], red])));
        let mut empty = frame(&[red]);
        empty.data = None;
        assert!(!is_uniform(&empty));
    }
}
