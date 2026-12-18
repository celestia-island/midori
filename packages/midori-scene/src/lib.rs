//! The scene document envelope.
//!
//! A scene is one TOML document. This crate owns only the *envelope*: the schema
//! generation, the scene id, an optional window specification and the tree of
//! nodes. It deliberately understands nothing about what a node *means*. Every
//! node carries a [`kind`](SceneNode::kind) and a raw
//! [`config`](SceneNode::config) table; the plugin that owns the kind is the
//! only thing allowed to interpret that table.
//!
//! # Layout of a scene document
//!
//! ```toml
//! schema = 1
//! id = "hello"
//!
//! [window]
//! title = "hello"
//! width = 1280
//! height = 720
//!
//! [[nodes]]
//! id = "root"
//! kind = "ui.node"
//! [nodes.config]
//! direction = "column"
//!
//!   [[nodes.children]]
//!   id = "title"
//!   kind = "ui.text"
//!   [nodes.children.config]
//!   text = "Hello"
//! ```
//!
//! The envelope keys of a node are exactly `id`, `kind`, `transform`, `config`
//! and `children`; any other key is an error, so a typo can never be mistaken
//! for plugin configuration (and plugin configuration can never shadow an
//! envelope key).

#![forbid(unsafe_code)]

pub mod error;

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use toml::Table;

/// The scene schema generation this crate speaks.
///
/// A document must state it explicitly, and any other value is rejected: the
/// field is a forward-compatibility tripwire, so an old engine refuses a newer
/// document instead of silently ignoring keys it does not know.
pub const SCENE_SCHEMA: u32 = 1;

/// A kind-specific configuration table, handed to a plugin exactly as written.
pub type RawConfig = Table;

/// A scene document: the envelope around a tree of nodes.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneDocument {
    /// The schema generation; must equal [`SCENE_SCHEMA`].
    pub schema: u32,
    /// The scene id (`^[a-z0-9][a-z0-9-]*$`).
    pub id: String,
    /// How the window presenting this scene should be created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowSpec>,
    /// How the scene is looked at. Two dimensions unless the document says
    /// otherwise, so that a scene written before this existed keeps working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraSpec>,
    /// Extra cameras that render the scene into named images instead of the
    /// window; see [`OffscreenCameraSpec`]. A document may name any number,
    /// or none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<OffscreenCameraSpec>,
    /// The root nodes of the scene; at least one is required.
    #[serde(default, rename = "nodes")]
    pub nodes: Vec<SceneNode>,
}

/// The window a scene asks for. Every field is optional in the document.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WindowSpec {
    /// The window title; defaults to the scene id.
    pub title: Option<String>,
    /// The window width in logical pixels.
    pub width: u32,
    /// The window height in logical pixels.
    pub height: u32,
    /// Whether the user may resize the window.
    pub resizable: bool,
    /// The clear color behind the scene, as a CSS-style hex string.
    pub background: Option<String>,
    /// The reference frame rate used only to translate a pinned `--at` time in
    /// seconds into a frame number for frame-clocked animation. Running scenes
    /// advance real rendered frames; they are not forced to this rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<f64>,
}

impl Default for WindowSpec {
    fn default() -> Self {
        Self {
            title: None,
            width: 1280,
            height: 720,
            resizable: true,
            background: None,
            frame_rate: None,
        }
    }
}

impl WindowSpec {
    /// The reference rate for second ↔ frame conversion, 60 when unwritten.
    pub fn frames_per_second(&self) -> f64 {
        self.frame_rate.unwrap_or(60.0)
    }
}

/// How a scene is looked at.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CameraSpec {
    /// Two or three dimensions.
    pub mode: CameraMode,
    /// The vertical field of view in degrees; three dimensions only.
    pub fov: f32,
    /// Where the camera stands, in world units.
    pub position: [f32; 3],
    /// The point the camera looks at, in world units; three dimensions only.
    pub look_at: [f32; 3],
    /// How the light the camera catches is mapped onto the screen.
    ///
    /// Left out means the engine's own answer — no tone curve at all, so that
    /// the colour a document names is the colour on screen. That is what every
    /// scene written before this key existed gets, and keeps getting.
    pub tonemapping: Option<TonemappingSpec>,
    /// The exposure multiplier applied to the scene's radiance before it is
    /// tone mapped: 2.0 is twice as bright as the same scene at 1.0.
    ///
    /// A multiplier and not an `EV100`, because that is the dial a scene author
    /// turns. Left out means Bevy's physical-camera default.
    pub exposure: Option<f32>,
    /// Who lights the three-dimensional world.
    pub lights: LightsSpec,
    /// How the three-dimensional world is projected onto the screen.
    ///
    /// Left out means a perspective camera with `fov`, which is what every
    /// document written before this key existed gets.
    pub projection: ProjectionSpec,
    /// A camera that moves on its own clock; see [`OrbitSpec`].
    ///
    /// Left out means the camera stands where `position` says. Written, the
    /// orbit decides where it stands at every moment, and `position` is only
    /// the answer for a document whose t is the orbit's phase.
    pub orbit: Option<OrbitSpec>,
    /// Distance fog, in three.js's two spellings. Left out means none.
    pub fog: Option<FogSpec>,
    /// A skybox behind everything, as three.js `scene.background` draws one.
    /// Left out means the window's colour.
    pub skybox: Option<SkyboxSpec>,
}

/// An extra camera that renders the scene into a named image instead of the
/// window — the offscreen view a mirror, a portal or a post chain samples.
///
/// The camera draws the same world the main camera draws, from where this
/// spec puts it, into a texture of exactly [`width`](Self::width) by
/// [`height`](Self::height) pixels; the window's size says nothing about it.
/// The scene may name any number of these, or none.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OffscreenCameraSpec {
    /// The name the renderer and the scene's own materials use for the image
    /// this camera draws into (`^[a-z0-9][a-z0-9-]*$`).
    pub id: String,
    /// Two or three dimensions. Only three is wired so far; a two-dimensional
    /// offscreen camera is a documented error until something needs one.
    pub mode: CameraMode,
    /// The vertical field of view in degrees; three dimensions only.
    pub fov: f32,
    /// Where the camera stands, in world units.
    pub position: [f32; 3],
    /// The point the camera looks at, in world units; three dimensions only.
    pub look_at: [f32; 3],
    /// How the light the camera catches is mapped onto its image. Left out
    /// means the engine's own answer — no tone curve — exactly as the main
    /// camera spells it.
    pub tonemapping: Option<TonemappingSpec>,
    /// The exposure multiplier applied before tone mapping. Left out means
    /// Bevy's physical-camera default, exactly as the main camera spells it.
    pub exposure: Option<f32>,
    /// How the three-dimensional world is projected. Left out means a
    /// perspective camera with `fov`.
    pub projection: ProjectionSpec,
    /// Distance fog for this view, in three.js's two spellings. Left out
    /// means the MAIN camera's fog — the same world, the same air.
    pub fog: Option<FogSpec>,
    /// The image's width in pixels.
    pub width: u32,
    /// The image's height in pixels.
    pub height: u32,
    /// Which render layers this camera draws. Left out means every layer the
    /// scene uses (0 and 1). A composer chain names them: the camera that
    /// renders the world takes layer 0, the one that looks at a screen takes
    /// the screen's layer, so no stage sees the one before its own.
    #[serde(default)]
    pub layers: Option<Vec<u32>>,
}

impl Default for OffscreenCameraSpec {
    /// An offscreen camera is three-dimensional by default — unlike the
    /// main camera, there is no window for a flat view to draw into — and
    /// otherwise takes the main camera's answers.
    fn default() -> Self {
        Self {
            id: String::new(),
            mode: CameraMode::ThreeD,
            fov: 45.0,
            position: [0.0, 0.0, 0.0],
            look_at: [0.0, 0.0, 0.0],
            tonemapping: None,
            exposure: None,
            projection: ProjectionSpec::Perspective,
            fog: None,
            width: 256,
            height: 256,
            layers: None,
        }
    }
}

/// How a three-dimensional camera projects the world onto the screen.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ProjectionSpec {
    /// The usual one: things further away look smaller, and `fov` is the
    /// vertical field of view in degrees.
    #[default]
    Perspective,
    /// Parallel lines stay parallel and nothing shrinks with distance —
    /// three.js's `OrthographicCamera`.
    Orthographic {
        /// The world height the viewport shows, in world units. The width
        /// follows the viewport's aspect ratio, which is what three.js's
        /// `left = -frustumSize * aspect / 2` does.
        frustum_height: f32,
        /// The distances the camera draws between, in world units.
        #[serde(default = "orthographic_near")]
        near: f32,
        /// The far clipping distance; see `near`.
        #[serde(default = "orthographic_far")]
        far: f32,
    },
}

/// The near plane three.js's orthographic examples use.
fn orthographic_near() -> f32 {
    0.1
}

/// The far plane three.js's orthographic examples use.
fn orthographic_far() -> f32 {
    100.0
}

/// A camera that travels as the scene's clock advances.
///
/// three.js's interactive examples move the camera in their frame loop —
/// `webgl_interactive_cubes`, for one:
///
/// ```text
/// theta += 0.1;
/// camera.position.x = radius * Math.sin( degToRad( theta ) );
/// camera.position.y = radius * Math.sin( degToRad( theta ) );
/// camera.position.z = radius * Math.cos( degToRad( theta ) );
/// camera.lookAt( scene.position );
/// ```
///
/// That is the shape this reproduces, quirk and all: `x` and `y` both take
/// `sin`, so the path is a circle in the plane `x = y` rather than a ring of
/// constant distance from the origin. A document that wanted a plain ring
/// would get a different picture, and the point of the matrix is the picture.
///
/// The clock is the scene's ([`SceneFrame`] / seconds), not the wall's, so a
/// still at `--at 2` is the picture of second two.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrbitSpec {
    /// The `radius` in the snippet above.
    pub radius: f32,
    /// How fast `theta` advances, in degrees per second of scene time. The
    /// example's `theta += 0.1` per frame at 60 frames a second is `6.0`.
    pub degrees_per_second: f32,
    /// Where `theta` stands at scene time zero, in degrees. The example's
    /// first drawn frame has already advanced once, which is `0.1`.
    #[serde(default)]
    pub phase_degrees: f32,
}

impl Default for CameraSpec {
    fn default() -> Self {
        Self {
            mode: CameraMode::TwoD,
            fov: 45.0,
            position: [0.0, 0.0, 0.0],
            look_at: [0.0, 0.0, 0.0],
            tonemapping: None,
            exposure: None,
            lights: LightsSpec::Default,
            projection: ProjectionSpec::Perspective,
            orbit: None,
            fog: None,
            skybox: None,
        }
    }
}

/// How a camera maps the light it catches onto the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum TonemappingSpec {
    /// No tone curve: the scene's colour is the screen's colour.
    #[serde(rename = "none")]
    None,
    /// The Academy curve, fitted — the one Godot 4 uses. Bright surfaces roll
    /// off towards white instead of clipping flat at it.
    #[serde(rename = "aces")]
    Aces,
    /// Reinhard's curve, `x / (1 + x)` on the exposed colour — three.js's
    /// `ReinhardToneMapping` and Bevy's `Reinhard` are the same formula, so
    /// the two agree on it once the exposure agrees (round 58).
    #[serde(rename = "reinhard")]
    Reinhard,
}

/// Who lights the three-dimensional world of a scene.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum LightsSpec {
    /// The engine's own light — a sun and a little ambient fill — which every
    /// three-dimensional scene has always had. A scene may place lights of its
    /// own on top of it.
    #[default]
    #[serde(rename = "default")]
    Default,
    /// Only the lights the scene places. A scene that places none is then
    /// unlit — which is what a scene proving its own lights work must be able
    /// to say.
    #[serde(rename = "scene")]
    Scene,
}

/// Distance fog, as three.js spells it: `Fog(color, near, far)` is a linear
/// fog whose factor is `smoothstep(near, far, depth)` and `FogExp2(color,
/// density)` is `1 - exp(-density² · depth²)`. The depth is the view-space
/// distance along the camera's axis, which is what three.js measures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FogSpec {
    /// three.js `Fog`.
    Linear {
        /// The fog's colour as a hex string, `#rrggbb`. White when left out.
        #[serde(default = "default_fog_color")]
        color: String,
        /// Where the fog begins, in world units from the camera.
        near: f32,
        /// Where the fog is complete, in world units from the camera.
        far: f32,
    },
    /// three.js `FogExp2`.
    Exponential {
        /// The fog's colour as a hex string, `#rrggbb`. White when left out.
        #[serde(default = "default_fog_color")]
        color: String,
        /// How thick the fog is.
        density: f32,
    },
}

fn default_fog_color() -> String {
    "#ffffff".to_string()
}

impl FogSpec {
    /// The fog's colour as written in the document.
    pub fn color(&self) -> &str {
        match self {
            FogSpec::Linear { color, .. } | FogSpec::Exponential { color, .. } => color,
        }
    }

    /// Whether the fog's numbers mean anything: a near past its far or a
    /// negative density would make the factor run outside 0..1.
    pub fn is_well_formed(&self) -> bool {
        match self {
            FogSpec::Linear { near, far, .. } => near.is_finite() && far.is_finite() && near < far,
            FogSpec::Exponential { density, .. } => density.is_finite() && *density > 0.0,
        }
    }
}

/// The sky behind the scene, in three.js's two spellings: six cube faces
/// (`CubeTextureLoader`: +x, -x, +y, -y, +z, -z) or one equirectangular image
/// (`EquirectangularReflectionMapping`, 2:1, the seam at the back). Exactly
/// one of the two.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkyboxSpec {
    /// six files, in three.js's order
    Faces {
        /// +x, -x, +y, -y, +z, -z, in three.js's `CubeTextureLoader` order
        faces: [String; 6],
    },
    /// one 2:1 image, longitude wrapping left to right
    Equirect {
        /// the 2:1 image: longitude wraps left to right, the seam at the back
        image: String,
    },
}

/// How many dimensions a scene's camera shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum CameraMode {
    /// A flat view: world x and y map to the window, y up.
    #[default]
    #[serde(rename = "2d")]
    TwoD,
    /// A perspective view of a three-dimensional scene.
    #[serde(rename = "3d")]
    ThreeD,
}

fn rotation_is_zero(rotation: &[f32; 3]) -> bool {
    *rotation == [0.0; 3]
}

fn scale_is_one(scale: &[f32; 3]) -> bool {
    *scale == [1.0; 3]
}

fn unit_scale() -> [f32; 3] {
    [1.0; 3]
}

/// A node's placement in world space. Interface nodes are positioned by layout
/// and ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransformSpec {
    /// Position along the x axis.
    pub x: f32,
    /// Position along the y axis.
    pub y: f32,
    /// Position along the z axis.
    pub z: f32,
    /// Intrinsic x-y-z Euler rotation in radians, about the node's local axes.
    #[serde(default, skip_serializing_if = "rotation_is_zero")]
    pub rotate: [f32; 3],
    /// Non-uniform size along each axis. Zero and negative values are allowed
    /// because they describe hidden and mirrored geometry respectively.
    #[serde(default = "unit_scale", skip_serializing_if = "scale_is_one")]
    pub scale: [f32; 3],
}

impl Default for TransformSpec {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            rotate: [0.0; 3],
            scale: [1.0; 3],
        }
    }
}

impl TransformSpec {
    /// Whether rotation is the identity used for default serialization.
    pub fn rotation_is_zero(&self) -> bool {
        rotation_is_zero(&self.rotate)
    }

    /// Whether scale is the identity used for default serialization.
    pub fn scale_is_one(&self) -> bool {
        scale_is_one(&self.scale)
    }
}

/// One node of a scene tree.
///
/// The engine never looks past the envelope keys. `config` belongs to whichever
/// plugin owns `kind`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneNode {
    /// The node id, unique within its scene (`^[a-z0-9][a-z0-9-]*$`).
    pub id: String,
    /// The node kind: dot-separated lowercase segments with a namespace, such
    /// as `ui.node` or `shape.rect`.
    pub kind: String,
    /// The node's placement in world space, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<TransformSpec>,
    /// The kind-specific configuration, interpreted only by the owning plugin.
    #[serde(default, skip_serializing_if = "Table::is_empty")]
    pub config: RawConfig,
    /// The node's children, in document order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<SceneNode>,
}

/// Something wrong with a scene document, tied to the node it concerns when it
/// concerns one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneIssue {
    /// The id of the offending node, or `None` for a document-level problem.
    pub node_id: Option<String>,
    /// What is wrong and, where it applies, what would be right.
    pub message: String,
}

impl fmt::Display for SceneIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.node_id {
            Some(id) => write!(f, "node `{id}`: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for SceneIssue {}

/// Why a scene document could not be read.
#[derive(Debug, thiserror::Error)]
pub enum SceneError {
    /// The file could not be read.
    #[error("cannot read scene `{label}`: {source}")]
    Io {
        /// The file path as given.
        label: String,
        /// The underlying failure.
        #[source]
        source: std::io::Error,
    },
    /// The text is not valid TOML for the envelope.
    #[error("scene `{label}` is not a valid scene document: {source}")]
    Parse {
        /// The file path, or `<string>` for text parsed in memory.
        label: String,
        /// The underlying failure.
        #[source]
        source: toml::de::Error,
    },
    /// The document parses but breaks a rule of the envelope.
    #[error("scene `{label}`: {issue}")]
    Invalid {
        /// The file path, or `<string>` for text parsed in memory.
        label: String,
        /// The first rule that was broken.
        issue: SceneIssue,
    },
}

const ID_RULE: &str = "lowercase letters, digits and hyphens, starting with a letter or digit";

/// Whether `value` satisfies the shared id rule `^[a-z0-9][a-z0-9-]*$`.
fn is_id(value: &str) -> bool {
    let mut chars = value.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Whether `value` is a well-formed kind: at least two dot-separated segments,
/// each satisfying the shared id rule. The namespace keeps kinds of different
/// plugins from colliding.
fn is_kind(value: &str) -> bool {
    value.split('.').count() >= 2 && value.split('.').all(is_id)
}

/// What is wrong with a camera, if anything. Checked here rather than where
/// the camera is built, so that `midori validate` reports it too.
fn camera_issues(camera: &CameraSpec) -> Vec<SceneIssue> {
    let mut issues = Vec::new();
    let finite = camera
        .position
        .iter()
        .chain(camera.look_at.iter())
        .all(|value| value.is_finite());
    if !finite {
        issues.push(SceneIssue {
            node_id: None,
            message: "camera `position` and `look_at` must be finite numbers".into(),
        });
    }
    if !camera.fov.is_finite() || !(0.0 < camera.fov && camera.fov < 180.0) {
        issues.push(SceneIssue {
            node_id: None,
            message: format!(
                "camera `fov` must be between 0 and 180 degrees, not {}",
                camera.fov
            ),
        });
    }
    if camera.mode == CameraMode::ThreeD && camera.position == camera.look_at {
        issues.push(SceneIssue {
            node_id: None,
            message: "a three-dimensional camera cannot look at the point it stands on: set \
                      `look_at` away from `position`"
                .into(),
        });
    }
    // An exposure of zero is a black frame and a negative one turns light into
    // darkness; neither is what an author means, and both are better said than
    // rendered.
    if let Some(exposure) = camera.exposure
        && !(exposure.is_finite() && exposure > 0.0)
    {
        issues.push(SceneIssue {
            node_id: None,
            message: format!(
                "camera `exposure` must be a positive, finite multiplier of the scene's \
                 radiance, not {exposure:?}"
            ),
        });
    }
    issues
}

/// The same checks as [`camera_issues`], for an offscreen camera, plus the
/// ones only an offscreen camera can trip: the image must have pixels, the
/// id must be a slug, and two cameras may not share one.
fn offscreen_camera_issues(cameras: &[OffscreenCameraSpec]) -> Vec<SceneIssue> {
    let mut issues = Vec::new();
    for camera in cameras {
        let finite = camera
            .position
            .iter()
            .chain(camera.look_at.iter())
            .all(|value| value.is_finite());
        if !finite {
            issues.push(SceneIssue {
                node_id: None,
                message: format!(
                    "camera `{}` `position` and `look_at` must be finite numbers",
                    camera.id
                ),
            });
        }
        if camera.mode != CameraMode::ThreeD {
            issues.push(SceneIssue {
                node_id: None,
                message: format!(
                    "camera `{}` is offscreen: only the three-dimensional mode is wired",
                    camera.id
                ),
            });
        }
        if !camera.fov.is_finite() || !(0.0 < camera.fov && camera.fov < 180.0) {
            issues.push(SceneIssue {
                node_id: None,
                message: format!(
                    "camera `{}` `fov` must be between 0 and 180 degrees, not {}",
                    camera.id, camera.fov
                ),
            });
        }
        if camera
            .layers
            .as_ref()
            .is_some_and(|layers| layers.is_empty() || layers.iter().any(|&l| l > 15))
        {
            issues.push(SceneIssue {
                node_id: None,
                message: format!(
                    "camera `{}` `layers` must name 1 to 16 layers in 0..=15",
                    camera.id
                ),
            });
        }
        if camera.width == 0 || camera.height == 0 {
            issues.push(SceneIssue {
                node_id: None,
                message: format!(
                    "camera `{}` draws into a {}x{} image: an offscreen image needs at \
                     least one pixel in each direction",
                    camera.id, camera.width, camera.height
                ),
            });
        }
    }
    // Two cameras drawing into one image would fight over it every frame.
    let slug = |id: &str| {
        id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    let mut seen: Vec<&str> = Vec::new();
    for camera in cameras {
        if !slug(&camera.id) {
            issues.push(SceneIssue {
                node_id: None,
                message: format!("camera id `{}` must match ^[a-z0-9][a-z0-9-]*$", camera.id),
            });
        }
        if seen.contains(&camera.id.as_str()) {
            issues.push(SceneIssue {
                node_id: None,
                message: format!("camera id `{}` is used twice", camera.id),
            });
        }
        seen.push(&camera.id);
    }
    issues
}

impl SceneDocument {
    /// Parses scene text. [`Self::parse`] validates as well; this only checks
    /// that the text has the shape of a scene document.
    pub fn from_text(text: &str) -> Result<Self, SceneError> {
        // The target type is spelled out: left to inference, the compiler
        // meets the `?` before the return type and falls back to `!`.
        let scene: Self = toml::from_str(text).map_err(|source| SceneError::Parse {
            label: "<string>".into(),
            source,
        })?;
        Ok(scene)
    }

    /// Parses and validates scene text.
    pub fn parse(text: &str) -> Result<Self, SceneError> {
        let scene = Self::from_text(text)?;
        scene.validate().map_err(|issue| SceneError::Invalid {
            label: "<string>".into(),
            issue,
        })?;
        Ok(scene)
    }

    /// Loads and validates a scene file.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, SceneError> {
        let path = path.as_ref();
        let label = path.display().to_string();
        let text = std::fs::read_to_string(path).map_err(|source| SceneError::Io {
            label: label.clone(),
            source,
        })?;
        let scene: Self = toml::from_str(&text).map_err(|source| SceneError::Parse {
            label: label.clone(),
            source,
        })?;
        scene
            .validate()
            .map_err(|issue| SceneError::Invalid { label, issue })?;
        Ok(scene)
    }

    /// Checks the envelope rules and returns every rule the document breaks.
    ///
    /// This does not and cannot check whether any plugin owns the kinds used;
    /// that needs a plugin registry and belongs to mounting.
    pub fn find_issues(&self) -> Vec<SceneIssue> {
        let mut issues = Vec::new();
        if self.schema != SCENE_SCHEMA {
            issues.push(SceneIssue {
                node_id: None,
                message: format!(
                    "unsupported schema {} (this engine speaks schema {SCENE_SCHEMA})",
                    self.schema
                ),
            });
        }
        if !is_id(&self.id) {
            issues.push(SceneIssue {
                node_id: None,
                message: format!("scene id `{}` is not {ID_RULE}", self.id),
            });
        }
        if let Some(window) = &self.window
            && (window.width == 0 || window.height == 0)
        {
            issues.push(SceneIssue {
                node_id: None,
                message: format!(
                    "window size {}x{} must be positive",
                    window.width, window.height
                ),
            });
        }
        if let Some(window) = &self.window
            && window
                .frame_rate
                .is_some_and(|rate| !rate.is_finite() || rate <= 0.0)
        {
            issues.push(SceneIssue {
                node_id: None,
                message: "window `frame_rate` must be a positive, finite number".into(),
            });
        }
        if let Some(camera) = &self.camera {
            issues.extend(camera_issues(camera));
        }
        issues.extend(offscreen_camera_issues(&self.cameras));
        // A scene draws something or it is not a scene: a node, or a sky.
        // A skybox alone is a picture (the three.js panorama examples are
        // exactly that), so it counts; an empty document still does not.
        let has_sky = self
            .camera
            .as_ref()
            .and_then(|camera| camera.skybox.as_ref())
            .is_some();
        if self.nodes.is_empty() && !has_sky {
            issues.push(SceneIssue {
                node_id: None,
                message: "a scene needs at least one node (`[[nodes]]`)".into(),
            });
        }

        let mut seen = BTreeSet::new();
        for node in self.nodes.iter().flat_map(SceneNode::subtree) {
            if !is_id(&node.id) {
                issues.push(SceneIssue {
                    node_id: Some(node.id.clone()),
                    message: format!("node id `{}` is not {ID_RULE}", node.id),
                });
            }
            if !seen.insert(node.id.as_str()) {
                issues.push(SceneIssue {
                    node_id: Some(node.id.clone()),
                    message: format!("node id `{}` is used more than once", node.id),
                });
            }
            if !is_kind(&node.kind) {
                issues.push(SceneIssue {
                    node_id: Some(node.id.clone()),
                    message: format!(
                        "kind `{}` is not namespaced (expected `<namespace>.<name>`, {ID_RULE} per segment)",
                        node.kind
                    ),
                });
            }
            if let Some(transform) = &node.transform
                && !(transform.x.is_finite()
                    && transform.y.is_finite()
                    && transform.z.is_finite()
                    && transform.rotate.iter().all(|value| value.is_finite())
                    && transform.scale.iter().all(|value| value.is_finite()))
            {
                issues.push(SceneIssue {
                    node_id: Some(node.id.clone()),
                    message: "transform coordinates must be finite numbers".into(),
                });
            }
        }
        issues
    }

    /// Checks the envelope rules, returning the first rule the document breaks.
    pub fn validate(&self) -> Result<(), SceneIssue> {
        match self.find_issues().into_iter().next() {
            Some(issue) => Err(issue),
            None => Ok(()),
        }
    }

    /// Visits every node of the scene in document order (parents before
    /// children).
    pub fn walk(&self) -> impl Iterator<Item = &SceneNode> {
        self.nodes.iter().flat_map(|node| node.subtree())
    }

    /// Finds the node with the given id.
    pub fn find(&self, id: &str) -> Option<&SceneNode> {
        self.walk().find(|node| node.id == id)
    }

    /// The node with `id`, to change it.
    ///
    /// The same walk as [`find`](Self::find), mutable: a tool call and a content
    /// pipeline both change a document in place, and a second implementation of
    /// the lookup is a second place for the tree to be walked differently.
    pub fn find_mut(&mut self, id: &str) -> Option<&mut SceneNode> {
        fn walk<'a>(nodes: &'a mut [SceneNode], id: &str) -> Option<&'a mut SceneNode> {
            for node in nodes {
                if node.id == id {
                    return Some(node);
                }
                if let Some(found) = walk(&mut node.children, id) {
                    return Some(found);
                }
            }
            None
        }
        walk(&mut self.nodes, id)
    }
}

impl FromStr for SceneDocument {
    type Err = SceneError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl SceneNode {
    /// Visits this node and all of its descendants in document order.
    ///
    /// The iterator is boxed because the walk is recursive.
    pub fn subtree(&self) -> Box<dyn Iterator<Item = &SceneNode> + '_> {
        Box::new(std::iter::once(self).chain(self.children.iter().flat_map(SceneNode::subtree)))
    }
}

/// The errors a plugin reports while mounting, and the config reader.
/// They live here, with the document, so a crate that only validates a
/// document does not need the engine to name an error.
pub use error::{MountError, parse_config};

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    // `r##` because the scene text itself contains `"#ff0000"`, which would
    // close an `r#"…"#` string early.
    const HELLO: &str = r##"
schema = 1
id = "hello"

[window]
title = "Hello"
width = 640
height = 480

[[nodes]]
id = "root"
kind = "ui.node"
[nodes.config]
direction = "column"

  [[nodes.children]]
  id = "title"
  kind = "ui.text"
  [nodes.children.config]
  text = "Hello"

    [[nodes.children.children]]
    id = "accent"
    kind = "shape.rect"
    [nodes.children.children.transform]
    x = 1.5
    [nodes.children.children.config]
    size = [10.0, 20.0]
    color = "#ff0000"
"##;

    fn err(text: &str) -> SceneError {
        SceneDocument::parse(text).unwrap_err()
    }

    fn invalid(text: &str) -> SceneIssue {
        match err(text) {
            SceneError::Invalid { issue, .. } => issue,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn parses_a_nested_scene() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        assert_eq!(scene.id, "hello");
        assert_eq!(scene.nodes.len(), 1);
        let window = scene.window.as_ref().unwrap();
        assert_eq!((window.width, window.height), (640, 480));
        assert!(window.resizable);

        let root = &scene.nodes[0];
        assert_eq!(root.kind, "ui.node");
        assert_eq!(root.config["direction"].as_str(), Some("column"));
        assert_eq!(root.children.len(), 1);

        let title = &root.children[0];
        assert_eq!(title.config["text"].as_str(), Some("Hello"));
        assert_eq!(title.children.len(), 1);

        let accent = &title.children[0];
        assert_eq!(
            accent.transform,
            Some(TransformSpec {
                x: 1.5,
                y: 0.0,
                z: 0.0,
                ..Default::default()
            })
        );
        assert_eq!(accent.config["size"][1].as_float(), Some(20.0));
        assert_eq!(accent.children.len(), 0);
    }

    #[test]
    fn walk_is_document_order() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        let ids: Vec<&str> = scene.walk().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["root", "title", "accent"]);
        assert_eq!(
            scene.find("accent").map(|node| node.kind.as_str()),
            Some("shape.rect")
        );
        assert_eq!(scene.find("missing"), None);
    }

    #[test]
    fn round_trips_through_toml() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        let text = toml::to_string(&scene).unwrap();
        assert_eq!(SceneDocument::parse(&text).unwrap(), scene);
    }

    #[test]
    fn transform_rotation_and_scale_round_trip_without_changing_old_defaults() {
        let old = toml::to_string(&TransformSpec::default()).unwrap();
        assert!(
            !old.contains("rotate"),
            "old documents gain no rotation: {old}"
        );
        assert!(!old.contains("scale"), "old documents gain no scale: {old}");

        let written = TransformSpec {
            x: 1.0,
            y: -2.0,
            z: 3.0,
            rotate: [0.3, 0.6, -0.2],
            scale: [2.0, 1.0, -1.0],
        };
        let text = toml::to_string(&written).unwrap();
        assert!(text.contains("rotate"), "{text}");
        assert!(text.contains("scale"), "{text}");
        assert_eq!(toml::from_str::<TransformSpec>(&text).unwrap(), written);
    }

    #[test]
    fn schema_is_required() {
        let SceneError::Parse { source, .. } =
            err("id = \"a\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n")
        else {
            panic!("expected a parse error");
        };
        assert!(source.to_string().contains("schema"), "{source}");
    }

    #[test]
    fn newer_schema_is_refused() {
        let issue = invalid(&HELLO.replacen("schema = 1", "schema = 2", 1));
        assert_eq!(issue.node_id, None);
        assert_eq!(
            issue.message,
            "unsupported schema 2 (this engine speaks schema 1)"
        );
    }

    #[test]
    fn unknown_envelope_keys_are_refused_at_every_level() {
        assert!(matches!(
            err(
                "schema = 1\nid = \"a\"\ncolour = \"red\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n"
            ),
            SceneError::Parse { .. }
        ));
        assert!(matches!(
            err(
                "schema = 1\nid = \"a\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\ntext = \"not config\"\n"
            ),
            SceneError::Parse { .. }
        ));
        let SceneError::Parse { source, .. } = err(
            "schema = 1\nid = \"a\"\n[window]\ntitle = \"t\"\nbackgroud = \"#000000\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n",
        ) else {
            panic!("expected a parse error");
        };
        assert!(source.to_string().contains("backgroud"), "{source}");
    }

    #[test]
    fn window_defaults_apply_when_absent_or_partial() {
        let scene = SceneDocument::parse(HELLO).unwrap();
        assert_eq!(scene.window.as_ref().unwrap().background, None);
        let bare =
            SceneDocument::parse("schema = 1\nid = \"a\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n")
                .unwrap();
        assert_eq!(bare.window, None);
        let partial = SceneDocument::parse(
            "schema = 1\nid = \"a\"\n[window]\nwidth = 10\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n",
        )
        .unwrap();
        assert_eq!(
            partial.window,
            Some(WindowSpec {
                width: 10,
                ..WindowSpec::default()
            })
        );
    }

    #[test]
    fn a_window_frame_rate_is_optional_positive_and_explicit() {
        let bare = WindowSpec::default();
        assert_eq!(bare.frames_per_second(), 60.0);
        assert!(!toml::to_string(&bare).unwrap().contains("frame_rate"));
        let text = "schema = 1\nid = \"a\"\n[window]\nframe_rate = 30.0\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n";
        let scene = SceneDocument::parse(text).unwrap();
        assert_eq!(scene.window.unwrap().frames_per_second(), 30.0);
        for rate in ["0.0", "-1.0", "nan", "inf"] {
            let text = text.replace("30.0", rate);
            assert_eq!(
                invalid(&text).message,
                "window `frame_rate` must be a positive, finite number"
            );
        }
    }

    #[test]
    fn document_level_rules() {
        let base = "schema = 1\nid = \"{}\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n";
        assert_eq!(
            invalid(&base.replace("{}", "Bad_Id")).message,
            "scene id `Bad_Id` is not lowercase letters, digits and hyphens, starting with a letter or digit"
        );
        let empty = "schema = 1\nid = \"a\"\n";
        assert_eq!(
            invalid(empty).message,
            "a scene needs at least one node (`[[nodes]]`)"
        );
        let zero =
            "schema = 1\nid = \"a\"\n[window]\nwidth = 0\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n";
        assert_eq!(invalid(zero).message, "window size 0x720 must be positive");
    }

    fn doc(node_id: &str, kind: &str) -> String {
        format!("schema = 1\nid = \"s\"\n[[nodes]]\nid = \"{node_id}\"\nkind = \"{kind}\"\n")
    }

    #[test]
    fn node_level_rules() {
        let bad_kind = invalid(&doc("n", "node"));
        assert_eq!(bad_kind.node_id.as_deref(), Some("n"));
        assert_eq!(
            bad_kind.message,
            "kind `node` is not namespaced (expected `<namespace>.<name>`, lowercase letters, digits and hyphens, starting with a letter or digit per segment)"
        );

        let bad_id = invalid(&doc("_n", "x.y"));
        assert_eq!(
            bad_id.message,
            "node id `_n` is not lowercase letters, digits and hyphens, starting with a letter or digit"
        );

        // The namespace is what keeps kinds apart: two segments are the floor.
        assert!(SceneDocument::parse(&doc("n", "ui.node")).is_ok());
        assert!(SceneDocument::parse(&doc("n", "shape.rect.v2")).is_ok());
        assert!(SceneDocument::parse(&doc("n", "Ui.Node")).is_err());
    }

    #[test]
    fn a_camera_that_cannot_draw_is_reported() {
        let scene = |camera: &str| {
            format!("schema = 1\nid = \"t\"\n{camera}\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n")
        };
        // Parsed, not validated: this asks what the rules say, rather than
        // whether the document loads.
        let issues = |camera: &str| {
            SceneDocument::from_text(&scene(camera))
                .map(|parsed| parsed.find_issues())
                .unwrap_or_else(|_| Vec::new())
        };
        // The default camera is flat and needs nothing said about it.
        assert!(issues("").is_empty());
        // A three-dimensional camera needs somewhere to stand and something
        // to look at.
        let standing_still = issues("[camera]\nmode = \"3d\"");
        assert!(
            standing_still
                .iter()
                .any(|issue| issue.message.contains("look at")),
            "{standing_still:?}"
        );
        assert!(
            issues(
                "[camera]\nmode = \"3d\"\nposition = [1.0, 2.0, 3.0]\nlook_at = [0.0, 0.0, 0.0]"
            )
            .is_empty()
        );
        // A field of view outside (0, 180) is not a lens.
        for fov in ["0.0", "180.0", "-30.0", "1e9"] {
            let found = issues(&format!("[camera]\nfov = {fov}"));
            assert!(
                found.iter().any(|issue| issue.message.contains("fov")),
                "fov {fov}: {found:?}"
            );
        }
        // A number that is not finite is refused, and so is a misspelled mode.
        // TOML's own spelling of a non-number: `nan`, not `NaN`.
        assert!(
            issues("[camera]\nposition = [0.0, 0.0, nan]")
                .iter()
                .any(|issue| issue.message.contains("finite")),
            "a position that is not a number is refused"
        );
        assert!(SceneDocument::parse(&scene("[camera]\nmode = \"4d\"")).is_err());
        assert!(SceneDocument::parse(&scene("[camera]\nmode = \"2d\"\nfov = 50.0")).is_ok());
    }

    #[test]
    fn duplicate_node_ids_are_reported_wherever_they_are() {
        let text = r#"
schema = 1
id = "s"
[[nodes]]
id = "a"
kind = "x.y"
[[nodes.children]]
id = "b"
kind = "x.y"
[[nodes]]
id = "a"
kind = "x.y"
[[nodes.children]]
id = "b"
kind = "x.z"
"#;
        let issues = SceneDocument::from_text(text).unwrap().find_issues();
        let ids: Vec<&str> = issues
            .iter()
            .filter_map(|issue| issue.node_id.as_deref())
            .collect();
        assert_eq!(ids, ["a", "b"]);
        assert!(
            issues
                .iter()
                .all(|issue| issue.message.contains("used more than once"))
        );
    }

    #[test]
    fn non_finite_transform_is_refused() {
        for field in [
            "x = nan",
            "rotate = [0.0, nan, 0.0]",
            "scale = [1.0, inf, 1.0]",
        ] {
            let text = format!(
                "schema = 1\nid = \"s\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n[nodes.transform]\n{field}\n"
            );
            assert_eq!(
                invalid(&text).message,
                "transform coordinates must be finite numbers"
            );
        }
    }

    /// A camera may say how its light is tone mapped, how much of it there is,
    /// and whether the engine lights the scene. Every one of the three is
    /// checked twice: that what the document says arrives, and that a document
    /// which says nothing arrives exactly as it always did.
    #[test]
    fn a_camera_carries_its_tonemapping_exposure_and_lights() {
        let scene = |camera: &str| {
            format!("schema = 1\nid = \"t\"\n{camera}\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n")
        };
        let camera_of = |camera: &str| {
            SceneDocument::parse(&scene(camera))
                .expect("the document loads")
                .camera
                .expect("the document has a camera")
        };

        // What the document writes is what the envelope holds.
        let written = camera_of(
            "[camera]\nmode = \"3d\"\nposition = [0.0, 1.0, 4.0]\nlook_at = [0.0, 0.0, -1.0]\n\
             tonemapping = \"aces\"\nexposure = 1.15\nlights = \"scene\"",
        );
        assert_eq!(written.tonemapping, Some(TonemappingSpec::Aces));
        assert_eq!(written.exposure, Some(1.15));
        assert_eq!(written.lights, LightsSpec::Scene);
        let written = camera_of("[camera]\ntonemapping = \"none\"\nexposure = 2.0");
        assert_eq!(written.tonemapping, Some(TonemappingSpec::None));
        assert_eq!(written.exposure, Some(2.0));

        // …and a camera that says none of it is the camera of every scene
        // written before these keys existed: no tone curve, no exposure of its
        // own, the engine's own light.
        let silent = camera_of(
            "[camera]\nmode = \"3d\"\nposition = [0.0, 1.0, 4.0]\nlook_at = [0.0, 0.0, -1.0]",
        );
        assert_eq!(silent.tonemapping, None);
        assert_eq!(silent.exposure, None);
        assert_eq!(silent.lights, LightsSpec::Default);
        // The three new fields are the old camera's behaviour: nothing else
        // about this document has changed.
        let mut old_camera = silent.clone();
        old_camera.tonemapping = None;
        old_camera.exposure = None;
        old_camera.lights = LightsSpec::Default;
        assert_eq!(old_camera, silent);
        // A scene with no `[camera]` table at all is the default camera.
        let bare =
            SceneDocument::parse("schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n")
                .expect("the document loads");
        assert_eq!(bare.camera, None);
        assert_eq!(CameraSpec::default().lights, LightsSpec::Default);
        assert!(CameraSpec::default().tonemapping.is_none());

        // The round trip keeps them: a document read and written again says
        // the same thing.
        let text = scene(
            "[camera]\nmode = \"3d\"\nposition = [0.0, 1.0, 4.0]\nlook_at = [0.0, 0.0, -1.0]\n\
             tonemapping = \"aces\"\nexposure = 0.75\nlights = \"scene\"",
        );
        let parsed = SceneDocument::parse(&text).expect("the document loads");
        let again = toml::to_string(&parsed).expect("the document writes");
        assert_eq!(
            SceneDocument::parse(&again).expect("the written document loads"),
            parsed
        );
    }

    /// An exposure that is not a positive multiplier is not rendered, it is
    /// reported — `0.0` is a black frame, a negative one turns light into
    /// darkness, and `nan` and infinity are not numbers a renderer can use.
    #[test]
    fn an_exposure_that_is_not_a_positive_number_is_reported() {
        let scene = |camera: &str| {
            format!("schema = 1\nid = \"t\"\n{camera}\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n")
        };
        let issues = |camera: &str| {
            SceneDocument::from_text(&scene(camera))
                .expect("the document is shaped like one")
                .find_issues()
        };
        // TOML's own spelling of a not-a-number: `nan`, not `NaN`.
        for exposure in ["0.0", "-1.0", "nan", "inf", "-inf"] {
            let shown = match exposure {
                "nan" => "NaN".to_owned(),
                "inf" => "inf".to_owned(),
                "-inf" => "-inf".to_owned(),
                other => other.to_owned(),
            };
            let found = issues(&format!("[camera]\nexposure = {exposure}"));
            assert_eq!(found.len(), 1, "exposure {exposure}: {found:?}");
            assert_eq!(found[0].node_id, None, "it is a document-level issue");
            assert!(
                found[0].message.contains("`exposure`"),
                "the message names the key: {}",
                found[0].message
            );
            assert!(
                found[0].message
                    == format!(
                        "camera `exposure` must be a positive, finite multiplier of the scene's \
                         radiance, not {shown}"
                    ),
                "exposure {exposure}: {}",
                found[0].message
            );
            // And the document does not load on account of it.
            assert!(
                SceneDocument::parse(&scene(&format!("[camera]\nexposure = {exposure}"))).is_err(),
                "exposure {exposure}"
            );
        }
        // A positive one is fine, and so is saying nothing.
        for exposure in ["1.0", "0.25", "1.15", "100.0"] {
            assert!(
                issues(&format!("[camera]\nexposure = {exposure}")).is_empty(),
                "exposure {exposure}"
            );
        }
        assert!(issues("").is_empty());
    }

    /// A value outside the two words the envelope speaks is refused by name at
    /// parse time: a document saying `"hdr"` must not be read as "something
    /// else, with a tone curve nobody chose".
    #[test]
    fn a_tonemapping_or_lights_word_that_does_not_exist_is_refused() {
        let scene = |camera: &str| {
            format!("schema = 1\nid = \"t\"\n{camera}\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n")
        };
        for camera in [
            "[camera]\ntonemapping = \"hdr\"",
            "[camera]\ntonemapping = \"ACES\"",
            "[camera]\ntonemapping = \"\"",
            "[camera]\ntonemapping = 1",
            "[camera]\nlights = \"sun\"",
            "[camera]\nlights = \"Scene\"",
            "[camera]\nlights = 0",
        ] {
            let error = SceneDocument::parse(&scene(camera))
                .err()
                .unwrap_or_else(|| panic!("`{camera}` must be refused by serde"));
            let SceneError::Parse { source, .. } = error else {
                panic!("expected a parse error for `{camera}`, got {error:?}");
            };
            let key = if camera.contains("tonemapping") {
                "tonemapping"
            } else {
                "lights"
            };
            assert!(
                source.to_string().contains(key),
                "`{camera}` says which key is wrong: {source}"
            );
        }
        // An unknown key in the camera table is refused too, as everywhere in
        // the envelope.
        let SceneError::Parse { source, .. } =
            SceneDocument::parse(&scene("[camera]\ntonemaping = \"aces\"")).unwrap_err()
        else {
            panic!("expected a parse error");
        };
        assert!(source.to_string().contains("tonemaping"), "{source}");
    }

    #[test]
    fn load_reports_a_missing_file_and_a_bad_document() {
        let dir = std::env::temp_dir().join(format!("midori-scene-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("missing.toml");
        assert!(matches!(
            SceneDocument::load(&path),
            Err(SceneError::Io { .. })
        ));

        std::fs::write(
            &path,
            "schema = 1\nid = \"\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n",
        )
        .unwrap();
        match SceneDocument::load(&path) {
            Err(SceneError::Invalid { label, issue }) => {
                assert_eq!(label, path.display().to_string());
                assert_eq!(
                    issue.message,
                    "scene id `` is not lowercase letters, digits and hyphens, starting with a letter or digit"
                );
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod projection_tests {
    use super::{CameraMode, CameraSpec, ProjectionSpec, SceneDocument};

    /// A document that names no projection keeps the perspective camera it
    /// has always had.
    #[test]
    fn a_document_without_a_projection_is_perspective() -> Result<(), toml::de::Error> {
        let camera: CameraSpec = toml::from_str("mode = \"3d\"\nfov = 70.0\n")?;
        assert_eq!(camera.projection, ProjectionSpec::Perspective);
        Ok(())
    }

    /// An orthographic camera, with the near and far planes three.js's
    /// examples use when they are left out.
    #[test]
    fn an_orthographic_camera_keeps_its_frustum_and_defaults_its_planes()
    -> Result<(), toml::de::Error> {
        let camera: CameraSpec = toml::from_str(
            "mode = \"3d\"\n[projection]\nkind = \"orthographic\"\nfrustum_height = 50.0\n",
        )?;
        assert_eq!(
            camera.projection,
            ProjectionSpec::Orthographic {
                frustum_height: 50.0,
                near: 0.1,
                far: 100.0
            }
        );
        Ok(())
    }

    /// Written out, it reads back as the same camera.
    #[test]
    fn an_orthographic_camera_round_trips_through_toml() -> Result<(), Box<dyn std::error::Error>> {
        let camera = CameraSpec {
            projection: ProjectionSpec::Orthographic {
                frustum_height: 50.0,
                near: 2.0,
                far: 300.0,
            },
            ..CameraSpec::default()
        };
        let written = toml::to_string(&camera)?;
        let read: CameraSpec = toml::from_str(&written)?;
        assert_eq!(read.projection, camera.projection);
        Ok(())
    }

    /// A document with no `[[cameras]]` parses with none — every scene
    /// written before the key existed keeps loading.
    #[test]
    fn a_document_without_offscreen_cameras_has_none() -> Result<(), Box<dyn std::error::Error>> {
        let scene = SceneDocument::from_text(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n",
        )?;
        assert!(scene.cameras.is_empty());
        Ok(())
    }

    /// An offscreen camera reads back with its id, its image size and its
    /// stance, and takes the main camera's defaults for the rest.
    #[test]
    fn an_offscreen_camera_reads_its_id_size_and_stance() -> Result<(), Box<dyn std::error::Error>>
    {
        let scene = SceneDocument::from_text(
            "schema = 1\nid = \"t\"\n\
             [[cameras]]\nid = \"mirror\"\nmode = \"3d\"\nfov = 50.0\n\
             position = [0.0, 1.0, 0.0]\nlook_at = [0.0, 0.0, -1.0]\nwidth = 256\nheight = 128\n\
             [[nodes]]\nid = \"n\"\nkind = \"x.y\"\n",
        )?;
        assert_eq!(scene.cameras.len(), 1);
        let camera = &scene.cameras[0];
        assert_eq!(camera.id, "mirror");
        assert_eq!(camera.fov, 50.0);
        assert_eq!(camera.position, [0.0, 1.0, 0.0]);
        assert_eq!(camera.width, 256);
        assert_eq!(camera.height, 128);
        assert_eq!(camera.mode, CameraMode::ThreeD);
        assert_eq!(camera.projection, ProjectionSpec::Perspective);
        assert_eq!(camera.tonemapping, None);
        assert_eq!(camera.exposure, None);
        Ok(())
    }

    /// The rules only an offscreen camera can trip: a flat mode, a zero
    /// pixel image, a non-slug id, and two cameras sharing a name.
    #[test]
    fn an_offscreen_camera_that_cannot_draw_is_reported() {
        let scene = |cameras: &str| {
            format!("schema = 1\nid = \"t\"\n{cameras}\n[[nodes]]\nid = \"n\"\nkind = \"x.y\"\n")
        };
        let issues = |cameras: &str| {
            SceneDocument::from_text(&scene(cameras))
                .map(|parsed| parsed.find_issues())
                .unwrap_or_else(|_| Vec::new())
        };
        let said = |cameras: &str, needle: &str| {
            issues(cameras)
                .iter()
                .any(|issue| issue.message.contains(needle))
        };
        let flat = "[[cameras]]\nid = \"a\"\nmode = \"2d\"\nposition = [0.0, 0.0, 0.0]\nlook_at = [0.0, 0.0, -1.0]\nwidth = 8\nheight = 8\n";
        let flat_said = said(flat, "only the three-dimensional mode is wired");
        assert!(flat_said, "{:?}", issues(flat));
        let empty = "[[cameras]]\nid = \"a\"\nmode = \"3d\"\nposition = [0.0, 0.0, 0.0]\nlook_at = [0.0, 0.0, -1.0]\nwidth = 0\nheight = 8\n";
        let empty_said = said(empty, "at least one pixel");
        assert!(empty_said, "{:?}", issues(empty));
        let named = "[[cameras]]\nid = \"Mirror Cam\"\nmode = \"3d\"\nposition = [0.0, 0.0, 0.0]\nlook_at = [0.0, 0.0, -1.0]\nwidth = 8\nheight = 8\n";
        let named_said = said(named, "must match ^[a-z0-9][a-z0-9-]*$");
        assert!(named_said, "{:?}", issues(named));
        let twice = "[[cameras]]\nid = \"a\"\nmode = \"3d\"\nposition = [0.0, 0.0, 0.0]\nlook_at = [0.0, 0.0, -1.0]\nwidth = 8\nheight = 8\n\
                     [[cameras]]\nid = \"a\"\nmode = \"3d\"\nposition = [1.0, 0.0, 0.0]\nlook_at = [0.0, 0.0, -1.0]\nwidth = 8\nheight = 8\n";
        let twice_said = said(twice, "is used twice");
        assert!(twice_said, "{:?}", issues(twice));
        // And a well-formed pair of cameras trips nothing.
        let good = twice.replace(
            "id = \"a\"\nmode = \"3d\"\nposition = [1.0",
            "id = \"b\"\nmode = \"3d\"\nposition = [1.0",
        );
        let good_issues = issues(&good);
        assert!(good_issues.is_empty(), "{good_issues:?}");
    }
}
