//! The engine: Bevy wiring around the plugin contract.
//!
//! This crate is deliberately thin. Reading a node and rendering it is the
//! plugin's job, and walking the tree is the dispatcher's
//! ([`mount_nodes`](midori_plugin::mount_nodes)); what is left for the engine
//! is to hold a scene and a plugin registry as resources, mount the scene
//! when the app starts, and put a camera behind it.
//!
//! ```no_run
//! use bevy::{app::prelude::*, DefaultPlugins};
//! use midori_engine::{window_plugin, MidoriPlugin};
//! use midori_plugin::{PluginRegistry, SceneDocument};
//! use midori_plugin_ui::UiPlugin;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let scene = SceneDocument::load("scenes/hello.toml")?;
//! let mut registry = PluginRegistry::empty();
//! registry.register(UiPlugin::new())?;
//! let mut app = App::new();
//! app.add_plugins(DefaultPlugins.set(window_plugin(&scene)));
//! app.add_plugins(MidoriPlugin::new(scene, registry));
//! app.run();
//! # Ok(()) }
//! ```
//!
//! Everything but the window can run without one: [`mount_into_world`] and
//! [`validate`] work on a bare [`World`], which is how scenes are checked and
//! how this crate is tested.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

mod skybox;
pub use skybox::{SkyboxPending, SkyboxSource};

use bevy::app::prelude::*;
use bevy::camera::Exposure;
use bevy::camera::PerspectiveProjection;
use bevy::camera::Projection;
use bevy::camera::visibility::Visibility;
use bevy::camera::{Camera, Camera2d, Camera3d, ClearColorConfig};
use bevy::color::HexColorError;
use bevy::ecs::prelude::*;
use bevy::light::GlobalAmbientLight;
use bevy::light::{AmbientLight, DirectionalLight};
use bevy::log::error;
use bevy::math::Vec3;
use bevy::render::view::{DebandDither, Tonemapping};
use bevy::transform::prelude::Transform;
use bevy::window::{ExitCondition, Window, WindowPlugin, WindowResolution};
use midori_plugin::midori_scene::{CameraMode, LightsSpec, TonemappingSpec};
use midori_plugin::{
    ColorSpec, PluginRegistry, RefreshCtx, Refreshed, SceneAssets, SceneDocument, SceneIssue,
    SceneMount, SceneNode, SceneNodeRef, Space, mount_node, mount_nodes,
};

/// The plugins a scene is mounted with.
#[derive(Debug, Resource)]
pub struct ScenePlugins(pub Arc<PluginRegistry>);

/// The scene the app was started with.
#[derive(Debug, Resource)]
pub struct LoadedScene(pub Arc<SceneDocument>);

/// Everything wrong with a scene, after the envelope rules and a full mount.
#[derive(Debug, Default, Clone, PartialEq, Eq, Resource)]
pub struct SceneReport {
    /// Each issue, in document order of the node it concerns.
    pub issues: Vec<SceneIssue>,
}

impl SceneReport {
    /// Whether nothing is wrong.
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }
}

/// The entity of every mounted scene node, by node id.
#[derive(Debug, Default, Clone, PartialEq, Eq, Resource)]
pub struct SceneNodes(pub BTreeMap<String, Entity>);

/// The texture the camera draws into, when there is no window.
#[derive(Debug, Resource, Clone)]
pub struct RenderInto(pub bevy::asset::Handle<bevy::image::Image>);

pub use midori_plugin::OffscreenImages;

/// The `[[cameras]]` entry an offscreen camera entity was mounted from, by
/// its id; sits on the camera so a tool can find the entity by name.
#[derive(Debug, Component, Clone)]
pub struct OffscreenCamera(pub String);

/// The `[[cameras]]` id whose image the still is read from — what
/// `render --target <id>` names. Every offscreen camera draws into an image
/// of its own (`OffscreenImages`); the CLI's capture re-points itself at
/// that image once the cameras are mounted, so the file holds the offscreen
/// view while the main camera keeps drawing its own.
#[derive(Debug, Resource, Clone)]
pub struct CaptureCamera {
    /// The `[[cameras]]` id the caller named.
    pub id: String,
    /// That camera's image, once `spawn_offscreen_cameras` has mounted it —
    /// what the still is read from. `None` until then, and for an id that
    /// names no mounted camera (which the CLI refuses earlier).
    pub image: Option<bevy::asset::Handle<bevy::image::Image>>,
}

/// Marks the entity a mounted scene hangs off.
#[derive(Debug, Component)]
pub struct SceneRoot {
    /// The id of the mounted scene.
    pub scene_id: String,
}

/// The window a scene asks for.
pub fn window_plugin(scene: &SceneDocument) -> WindowPlugin {
    let spec = scene.window.clone().unwrap_or_default();
    let mut resolution = WindowResolution::new(spec.width, spec.height);
    // A fixed scale factor keeps pixel-based verification reproducible: the
    // framebuffer is exactly the requested size whatever the desktop does.
    resolution = resolution.with_scale_factor_override(1.0);
    WindowPlugin {
        primary_window: Some(Window {
            title: spec.title.unwrap_or_else(|| scene.id.clone()),
            resolution,
            resizable: spec.resizable,
            ..Default::default()
        }),
        primary_cursor_options: None,
        exit_condition: ExitCondition::OnPrimaryClosed,
        close_when_requested: true,
    }
}

/// The window spec's background as a color, when it is written correctly.
fn background(scene: &SceneDocument) -> Option<Result<ColorSpec, HexColorError>> {
    scene
        .window
        .as_ref()
        .and_then(|window| window.background.as_deref())
        .map(ColorSpec::parse)
}

/// What the camera clears the window with, going by the scene's window spec.
pub fn clear_color(scene: &SceneDocument) -> ClearColorConfig {
    background(scene)
        .and_then(Result::ok)
        .map(|color| ClearColorConfig::Custom(color.color()))
        .unwrap_or_default()
}

fn window_issues(scene: &SceneDocument) -> Vec<SceneIssue> {
    let Some(Err(source)) = background(scene) else {
        return Vec::new();
    };
    vec![SceneIssue {
        node_id: None,
        message: format!(
            "window background `{}` is not a CSS-style hex color such as `#0b1020`: {source}",
            scene
                .window
                .as_ref()
                .and_then(|window| window.background.as_deref())
                .unwrap_or_default()
        ),
    }]
}

/// Checks a scene and mounts it into an existing world, through the given
/// plugins.
///
/// Returns the scene root and everything that went wrong. The envelope rules
/// are checked here, so no caller has to remember to: a document that breaks
/// one is not mounted at all. Otherwise, on a problem the node concerned is
/// absent from the world and listed in the report; nothing else about the
/// mount changes.
pub fn mount_into_world(
    world: &mut World,
    scene: &SceneDocument,
    registry: &PluginRegistry,
) -> (Entity, SceneReport) {
    let mut issues = scene.find_issues();
    issues.extend(window_issues(scene));
    // The root carries a transform and visibility of its own: nodes with a
    // transform (sprites) propagate theirs to their parent, and Bevy warns
    // about a parent that has none.
    let root = world
        .spawn((
            SceneRoot {
                scene_id: scene.id.clone(),
            },
            Transform::default(),
            Visibility::default(),
        ))
        .id();
    if !issues.is_empty() {
        world.insert_resource(SceneNodes::default());
        return (root, SceneReport { issues });
    }
    let mount = {
        let mut spawner = ChildSpawner::new(world, root);
        mount_nodes(&mut spawner, &scene.nodes, registry)
    };
    issues.extend(mount.issues.into_iter().map(SceneIssue::from));
    world.insert_resource(SceneNodes(mount.nodes));
    (root, SceneReport { issues })
}

/// Takes the mounted scene out of `world`: the scene root and every entity
/// mounted for a node, each with everything below it.
///
/// This is the inverse of [`mount_into_world`]. A process that shows a scene
/// while the scene is being edited does not patch the world towards each
/// change — it takes the scene out and mounts the document again, so the
/// world is always exactly what a fresh start would have made of the
/// document, whatever was changed and however. Says how many entities it took
/// out itself; a node that went with its parent is not counted twice.
///
/// An interface node lifted to a UI root is not below the scene root (see
/// [`midori_plugin::mount_nodes`]), which is why nodes are looked for by
/// their marker and not by walking down from the root.
pub fn unmount_scene(world: &mut World) -> usize {
    // Read first and remove after: nothing can be removed while the query
    // that found it is alive.
    let mut mounted: Vec<Entity> = world
        .query_filtered::<Entity, With<SceneNodeRef>>()
        .iter(world)
        .collect();
    mounted.extend(
        world
            .query_filtered::<Entity, With<SceneRoot>>()
            .iter(world),
    );
    let mut taken = 0;
    for entity in mounted {
        // A node already taken out with its parent is simply gone.
        if let Ok(entity) = world.get_entity_mut(entity) {
            entity.despawn();
            taken += 1;
        }
    }
    world.insert_resource(SceneNodes::default());
    taken
}

/// Replaces the mounted scene with `scene`: the old one comes out whole, and
/// the new one goes in as if the application had just started on it.
///
/// Returns the new scene root and everything wrong with the new scene.
pub fn remount_into_world(
    world: &mut World,
    scene: &SceneDocument,
    registry: &PluginRegistry,
) -> (Entity, SceneReport) {
    unmount_scene(world);
    mount_into_world(world, scene, registry)
}

/// What showing an edited scene did to the world that was already showing it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reconciled {
    /// Nodes left exactly as they were, with everything under them.
    pub kept: usize,
    /// Nodes whose change was applied where they stood.
    pub refreshed: usize,
    /// Nodes mounted again, with everything under them.
    pub remounted: usize,
    /// Nodes taken out because the document no longer has them, or cannot
    /// show them.
    pub removed: usize,
}

/// Makes the mounted scene show `scene` — by changing what the edit changed,
/// and nothing else.
///
/// [`remount_into_world`] takes a scene out and mounts it again, which is
/// always right; what it costs is that nothing survives an edit. A model is
/// instantiated a frame after it is spawned, so every model in the scene is
/// missing for one frame after every edit — measured on the real binary:
/// the frame an edit was mounted in had 0 pixels of either of two untouched
/// cubes. This walks the shown document and the new one together instead:
///
/// - a subtree the document does not mention in any change is left alone;
/// - a node that only moved has its transform set, by the dispatcher, which
///   is who set it the first time;
/// - a node whose configuration changed is asked of its plugin in place
///   ([`ScenePlugin::refresh`]), and mounted again only if the plugin cannot;
/// - under an interface node whose children came, went or changed places,
///   they are all mounted again in the document's order, because interface
///   nodes stack in that order and a node mounted again goes to the end of
///   its parent's children; under the scene root or a world node, where the
///   order is not seen, only what the change named is touched.
///
/// Returns what was done, and everything wrong with the scene as shown.
pub fn reconcile_into_world(
    world: &mut World,
    scene: &SceneDocument,
    registry: &PluginRegistry,
) -> (Reconciled, SceneReport) {
    let mut issues = scene.find_issues();
    issues.extend(window_issues(scene));
    // What is shown now, and where its root is. Without either there is
    // nothing to reconcile against; with an envelope rule broken there must
    // not be (such a document is not mounted, and the gate on the tool
    // surface does not let one through).
    let root = world
        .query_filtered::<Entity, With<SceneRoot>>()
        .single(world)
        .ok();
    let shown = world
        .get_resource::<LoadedScene>()
        .map(|loaded| loaded.0.clone());
    if !issues.is_empty() {
        let (_root, report) = remount_into_world(world, scene, registry);
        return (Reconciled::default(), report);
    }
    let (Some(root), Some(shown)) = (root, shown) else {
        let (_root, report) = remount_into_world(world, scene, registry);
        return (Reconciled::default(), report);
    };
    let mut work = Reconciling {
        nodes: world.resource::<SceneNodes>().0.clone(),
        plan: Reconciled::default(),
        issues: Vec::new(),
    };
    work.children(world, root, &shown.nodes, &scene.nodes, None, registry);
    world.insert_resource(SceneNodes(work.nodes.clone()));
    world.insert_resource(LoadedScene(Arc::new(scene.clone())));
    (
        work.plan,
        SceneReport {
            issues: work.issues,
        },
    )
}

/// The work of a reconciliation: the node entities as they stand, and the
/// account of what has been done to them.
struct Reconciling {
    nodes: BTreeMap<String, Entity>,
    plan: Reconciled,
    issues: Vec<SceneIssue>,
}

impl Reconciling {
    /// Brings the scene children of `parent` from `before` to `after`.
    /// `space` is the space of `parent`'s kind (none under the scene root).
    fn children(
        &mut self,
        world: &mut World,
        parent: Entity,
        before: &[SceneNode],
        after: &[SceneNode],
        space: Option<Space>,
        registry: &PluginRegistry,
    ) {
        if before == after {
            self.plan.kept += under(after);
            return;
        }
        let same_ids = before.len() == after.len()
            && before.iter().zip(after).all(|(was, now)| was.id == now.id);
        if same_ids {
            for (was, now) in before.iter().zip(after) {
                self.node(world, parent, was, now, space, registry);
            }
            return;
        }
        // An object came, went, or changed places among its siblings.
        if space == Some(Space::Interface) {
            // Interface nodes stack in the order of their parent's children,
            // and a node mounted again goes to the end of them. The order is
            // part of what the document says, so under an interface node they
            // are all taken out and mounted again in it.
            for was in before {
                self.take_out(world, was);
            }
            // One by one, under `parent`, in the space its kind lives in:
            // `mount_nodes` is for a scene's top-level nodes, and mounts them
            // as such (an interface node among them is lifted to a UI root).
            let mut mount = SceneMount::default();
            {
                let mut spawner = ChildSpawner::new(world, parent);
                for now in after {
                    let one = mount_node(&mut spawner, now, registry, space);
                    mount.nodes.extend(one.nodes);
                    mount.issues.extend(one.issues);
                }
            }
            self.issues
                .extend(mount.issues.iter().cloned().map(SceneIssue::from));
            self.nodes.extend(mount.nodes);
            self.plan.remounted += under(after);
        } else {
            // Under the scene root or a world node the order is not seen, so
            // nothing is disturbed that the change did not name.
            for now in after {
                match before.iter().find(|was| was.id == now.id) {
                    Some(was) if was == now => self.plan.kept += now.subtree().count(),
                    Some(was) => self.node(world, parent, was, now, space, registry),
                    None => self.mount_again(world, parent, None, now, space, registry),
                }
            }
        }
        self.plan.removed += before
            .iter()
            .filter(|was| after.iter().all(|now| now.id != was.id))
            .map(|was| {
                self.take_out(world, was);
                was.subtree().count()
            })
            .sum::<usize>();
    }

    /// Brings one node, mounted as `was`, to `now`.
    fn node(
        &mut self,
        world: &mut World,
        parent: Entity,
        was: &SceneNode,
        now: &SceneNode,
        parent_space: Option<Space>,
        registry: &PluginRegistry,
    ) {
        let Some(&entity) = self.nodes.get(&now.id) else {
            // It was never mounted — refused before — so there is nothing to
            // change: it is tried again, the way a node that arrives is.
            self.mount_again(world, parent, None, now, parent_space, registry);
            return;
        };
        let space = registry.space_of(&now.kind);
        let mut changed_here = false;
        let mut again = was.kind != now.kind;
        if !again && was.config != now.config {
            match registry.kind_owner(&now.kind) {
                None => again = true,
                Some(plugin) => {
                    let refreshed = world
                        .get_entity_mut(entity)
                        .ok()
                        .map(|mut target| {
                            plugin.refresh(was, now, &mut RefreshCtx::for_entity(&mut target))
                        })
                        .unwrap_or(Ok(Refreshed::NeedsMount));
                    match refreshed {
                        Ok(Refreshed::Applied) => changed_here = true,
                        Ok(Refreshed::NeedsMount) => again = true,
                        Err(error) => {
                            // `now` cannot be shown: the node is left out and
                            // the error reported, as a refused mount is.
                            let gone = now.subtree().count();
                            self.issues
                                .push(error.with_unmounted_under(gone.saturating_sub(1)).into());
                            self.take_out(world, now);
                            self.plan.removed += gone;
                            return;
                        }
                    }
                }
            }
        }
        if again {
            self.mount_again(world, parent, Some(entity), now, parent_space, registry);
            return;
        }
        if was.transform != now.transform {
            // The dispatcher set the transform the first time, and sets it
            // now: a world node always has one, declared or not; for an
            // interface node it is inert and only kept as written.
            if let Ok(mut target) = world.get_entity_mut(entity) {
                match (now.transform, space) {
                    (Some(spec), _) => {
                        target.insert(Transform::from_xyz(spec.x, spec.y, spec.z));
                    }
                    (None, Some(Space::World)) => {
                        target.insert(Transform::default());
                    }
                    (None, _) => {}
                }
            }
            changed_here = true;
        }
        if changed_here {
            self.plan.refreshed += 1;
        } else {
            // Gone through and found unchanged: kept, like a whole subtree
            // the document did not mention is.
            self.plan.kept += 1;
        }
        self.children(world, entity, &was.children, &now.children, space, registry);
    }

    /// Takes a node out, and mounts `now` under `parent` in its place.
    fn mount_again(
        &mut self,
        world: &mut World,
        parent: Entity,
        was: Option<Entity>,
        now: &SceneNode,
        parent_space: Option<Space>,
        registry: &PluginRegistry,
    ) {
        // Where the old node stood among the parent's children, so the new
        // one goes back to it rather than to the end.
        let place = was.and_then(|entity| {
            world
                .get_entity(parent)
                .ok()
                .and_then(|parent| parent.get::<Children>())
                .and_then(|children| children.iter().position(|child| child == entity))
        });
        if let Some(entity) = was {
            if let Ok(target) = world.get_entity_mut(entity) {
                target.despawn();
            }
            self.forget(now);
        }
        let mount = {
            let mut spawner = ChildSpawner::new(world, parent);
            mount_node(&mut spawner, now, registry, parent_space)
        };
        self.issues
            .extend(mount.issues.iter().cloned().map(SceneIssue::from));
        if let (Some(place), Some(&fresh)) = (place, mount.nodes.get(&now.id))
            && let Ok(mut target) = world.get_entity_mut(parent)
            && target
                .get::<Children>()
                .is_some_and(|children| children.contains(&fresh))
        {
            // A node lifted to a UI root is not among them and keeps its new
            // place; it has no old one to go back to.
            target.insert_children(place, &[fresh]);
        }
        self.nodes.extend(mount.nodes);
        self.plan.remounted += now.subtree().count();
    }

    /// Takes a node and everything written under it out of the world.
    fn take_out(&mut self, world: &mut World, node: &SceneNode) {
        if let Some(&entity) = self.nodes.get(&node.id)
            && let Ok(target) = world.get_entity_mut(entity)
        {
            target.despawn();
        }
        self.forget(node);
    }

    fn forget(&mut self, node: &SceneNode) {
        for descendant in node.subtree() {
            self.nodes.remove(&descendant.id);
        }
    }
}

/// How many nodes a forest holds, roots and all below them.
fn under(nodes: &[SceneNode]) -> usize {
    nodes.iter().map(|node| node.subtree().count()).sum()
}

/// Checks a scene without a window: the envelope rules, then a full mount into
/// a throwaway world so that every plugin sees its own configuration.
pub fn validate(scene: &SceneDocument, registry: &PluginRegistry) -> SceneReport {
    validate_in(scene, registry, None)
}

/// [`validate`], with the scene's files read from `assets`.
///
/// A plugin that checks its asset — a model file that must exist — needs to
/// look where the scene would: a scene validated from one directory and run
/// from another must give the same answer.
pub fn validate_in(
    scene: &SceneDocument,
    registry: &PluginRegistry,
    assets: Option<std::path::PathBuf>,
) -> SceneReport {
    let mut world = World::new();
    world.insert_resource(SceneAssets::new(assets.unwrap_or_default()));
    let (_root, report) = mount_into_world(&mut world, scene, registry);
    report
}

/// The engine plugin: mounts the loaded scene at startup, behind a camera.
pub struct MidoriPlugin {
    scene: Arc<SceneDocument>,
    registry: Arc<PluginRegistry>,
    assets: Option<std::path::PathBuf>,
    /// Where the camera draws, when it is not a window.
    render_target: Option<bevy::asset::Handle<bevy::image::Image>>,
}

impl MidoriPlugin {
    /// Mounts `scene` with `registry`.
    pub fn new(scene: SceneDocument, registry: PluginRegistry) -> Self {
        Self {
            scene: Arc::new(scene),
            registry: Arc::new(registry),
            assets: None,
            render_target: None,
        }
    }

    /// Reads the scene's files — models, fonts, sounds — from `root`.
    ///
    /// A scene names an asset by a path relative to itself, so a scene and
    /// the files it uses travel together. Without this, relative paths are
    /// read from the process's working directory.
    pub fn with_assets(mut self, root: impl Into<std::path::PathBuf>) -> Self {
        self.assets = Some(root.into());
        self
    }

    /// Mounts a scene and a registry that are already shared.
    pub fn shared(scene: Arc<SceneDocument>, registry: Arc<PluginRegistry>) -> Self {
        Self {
            scene,
            registry,
            assets: None,
            render_target: None,
        }
    }

    /// Draws into `target` instead of the window.
    ///
    /// A headless renderer has no window to draw into, and the camera is the
    /// thing that chooses: an image target is rendered by the same path with
    /// no surface behind it, which is what makes a still possible on a machine
    /// with no display server.
    pub fn with_render_target(mut self, target: bevy::asset::Handle<bevy::image::Image>) -> Self {
        self.render_target = Some(target);
        self
    }
}

impl Plugin for MidoriPlugin {
    fn build(&self, app: &mut App) {
        for plugin in self.registry.plugins() {
            plugin.build(app);
        }
        if let Some(target) = &self.render_target {
            app.insert_resource(RenderInto(target.clone()));
        }
        app.insert_resource(SceneAssets::new(self.assets.clone().unwrap_or_default()))
            .insert_resource(ScenePlugins(self.registry.clone()))
            .insert_resource(LoadedScene(self.scene.clone()))
            .add_systems(Startup, spawn_camera)
            .add_systems(Startup, spawn_offscreen_cameras.after(spawn_camera))
            .add_systems(
                Startup,
                mount_loaded_scene
                    .after(spawn_camera)
                    .after(spawn_offscreen_cameras),
            )
            .add_systems(bevy::app::Update, skybox::finish_skyboxes)
            // An orbiting camera is placed every frame from the scene's own
            // clock; see `orbit_position`.
            .add_systems(bevy::app::PostUpdate, place_orbiting_cameras);
    }
}

/// Where an orbiting camera stands at `seconds` of scene time.
///
/// The snippet this reproduces is in [`midori_scene::OrbitSpec`]:
/// `x` and `y` both take the sine, so the path is a circle in the plane
/// `x = y`, not a ring of constant distance. Reproducing the quirk is the
/// point — a document that wanted a ring would be a different document.
pub fn orbit_position(orbit: midori_scene::OrbitSpec, seconds: f64) -> Vec3 {
    let theta =
        (orbit.phase_degrees as f64 + orbit.degrees_per_second as f64 * seconds).to_radians();
    let radius = orbit.radius as f64;
    Vec3::new(
        (radius * theta.sin()) as f32,
        (radius * theta.sin()) as f32,
        (radius * theta.cos()) as f32,
    )
}

/// Move every orbiting camera to where the scene's clock says it stands.
///
/// Runs in `PostUpdate`, before the frame is extracted, and after the clock
/// advanced — so a still pinned at `--at 2` is the picture of second two, and
/// a windowed run moves the way three.js's frame loop does.
fn place_orbiting_cameras(
    clock: Option<Res<midori_plugin::SceneClock>>,
    scene: Option<Res<LoadedScene>>,
    mut cameras: Query<&mut Transform, With<Camera3d>>,
) {
    let (Some(clock), Some(scene)) = (clock, scene) else {
        return;
    };
    let Some(camera) = scene.0.camera.as_ref() else {
        return;
    };
    let Some(orbit) = camera.orbit else {
        return;
    };
    let Some(mut transform) = cameras.iter_mut().next() else {
        return;
    };
    transform.translation = orbit_position(orbit, clock.seconds);
    *transform = transform.looking_at(Vec3::from_array(camera.look_at), Vec3::Y);
}

fn spawn_camera(world: &mut World) {
    let (clear, camera) = {
        let scene = world.resource::<LoadedScene>();
        (
            clear_color(&scene.0),
            scene.0.camera.clone().unwrap_or_default(),
        )
    };
    // A headless renderer has no window: the camera draws into a texture, and
    // everything else about it is the same. The one exception is the interface:
    // a UI root with no `UiTargetCamera` is drawn to "the default UI camera",
    // which without a window is nobody — so this camera says it is the one.
    // (Without this the still of a UI scene is its background and nothing
    // else, measured.)
    // The still's image is the main camera's. An offscreen camera the still
    // is read from (`--target <id>`) draws into an image of its OWN and the
    // caller re-points the still at it; the main camera keeps drawing here,
    // because a screen showing the main view reads this image.
    let target = world
        .get_resource::<RenderInto>()
        .map(|into| bevy::camera::RenderTarget::Image(into.0.clone().into()));
    let headless = target.is_some();
    // Both parts are given in one spawn: a camera without its kind has no
    // render graph to draw with, and Bevy says so.
    match camera.mode {
        CameraMode::TwoD => {
            let mut entity = world.spawn((
                Camera2d,
                Camera {
                    clear_color: clear,
                    ..Default::default()
                },
            ));
            if let Some(target) = target.clone() {
                entity.insert((target, bevy::ui::IsDefaultUiCamera));
            }
            let _ = headless;
        }
        CameraMode::ThreeD => {
            // A perspective camera, standing where the document puts it and
            // looking where the document points. The near plane is small and
            // the far plane generous: a scene is a document, and a model that
            // steps outside a guessed range should still be drawn.
            //
            // The document says what color a model is; a tone curve would put
            // another answer on screen, and dithering would wobble it by a bit
            // per pixel. So the camera tone maps nothing and dithers nothing
            // unless the document asks for a curve by name — colour grading
            // belongs to a presentation pass, not to the scene.
            let tonemapping = match camera.tonemapping {
                Some(TonemappingSpec::Aces) => Tonemapping::AcesFitted,
                Some(TonemappingSpec::Reinhard) => Tonemapping::Reinhard,
                Some(TonemappingSpec::None) | None => Tonemapping::None,
            };
            let mut entity = world.spawn((
                Camera3d::default(),
                Camera {
                    clear_color: clear,
                    ..Default::default()
                },
                match camera.projection {
                    midori_scene::ProjectionSpec::Perspective => {
                        Projection::Perspective(PerspectiveProjection {
                            fov: camera.fov.to_radians(),
                            near: 0.05,
                            far: 5_000.0,
                            ..Default::default()
                        })
                    }
                    // three.js's orthographic examples fix the *height* and let the
                    // width follow the aspect ratio (`left = -frustumSize * aspect
                    // / 2`), which is `FixedVertical`.
                    midori_scene::ProjectionSpec::Orthographic {
                        frustum_height,
                        near,
                        far,
                    } => Projection::Orthographic(bevy::camera::OrthographicProjection {
                        scaling_mode: bevy::camera::ScalingMode::FixedVertical {
                            viewport_height: frustum_height,
                        },
                        near,
                        far,
                        ..bevy::camera::OrthographicProjection::default_3d()
                    }),
                },
                Transform::from_translation(Vec3::from_array(camera.position))
                    .looking_at(Vec3::from_array(camera.look_at), Vec3::Y),
                tonemapping,
                DebandDither::Disabled,
                // Layer 0: the world. The screens that show the main view
                // live on layer 1 (the dress puts them there), so this camera
                // never draws the image it is drawing into.
                bevy::camera::visibility::RenderLayers::layer(0),
                // The shadow LOD origin: bevy computes point/spot cubemap
                // visibility from a window-rendering camera when there is
                // one, and this camera renders to an image instead — without
                // an explicit origin the cubemaps' visible lists stay empty
                // and every placed lamp reads fully shadowed (measured round
                // 275: a lit room went black the moment its lamp cast).
                bevy::camera::ShadowLodOrigin,
            ));
            // The document's fog, mounted as Bevy's own `DistanceFog` so the
            // PBR path draws it (Bevy's ramp, not three.js's — the Lambert and
            // Phong modes recompute three.js's ramp in `basic.wesl` from the
            // same uniform). A malformed fog is dropped with a line of log:
            // the document's camera is already up, and a missing fog is a
            // lesser wrong than a fog that runs outside 0..1.
            if let Some(fog) = camera.fog.as_ref() {
                let color = midori_plugin::values::ColorSpec::parse(fog.color())
                    .map(|spec| spec.color())
                    .unwrap_or(bevy::color::Color::WHITE);
                let falloff = match fog {
                    midori_scene::FogSpec::Linear { near, far, .. } => {
                        bevy::pbr::FogFalloff::Linear {
                            start: *near,
                            end: *far,
                        }
                    }
                    midori_scene::FogSpec::Exponential { density, .. } => {
                        bevy::pbr::FogFalloff::ExponentialSquared { density: *density }
                    }
                };
                if fog.is_well_formed() {
                    entity.insert(bevy::pbr::DistanceFog {
                        color,
                        directional_light_color: bevy::color::Color::NONE,
                        directional_light_exponent: 1.0,
                        falloff,
                    });
                } else {
                    bevy::log::warn!("midori: the camera's fog is malformed and was dropped");
                }
            }
            // The document's exposure is a multiplier of the scene's radiance;
            // Bevy takes an `EV100`. They are two spellings of one number:
            // `Exposure::exposure()` is `exp2(-ev100) / 1.2`
            // (`bevy_camera-0.20.1/src/camera.rs`), so an `ev100` of
            // `-log2(x * 1.2)` puts exactly `x` on the radiance. A document
            // that names no multiplier gets no `Exposure` at all, and with it
            // Bevy's physical-camera default — which is what every scene had
            // before this key existed.
            if let Some(multiplier) = camera.exposure {
                entity.insert(Exposure {
                    ev100: -(multiplier * 1.2).log2(),
                });
            }
            if let Some(target) = target {
                entity.insert((target, bevy::ui::IsDefaultUiCamera));
            }
            let camera_entity = entity.id();
            // `lights = "scene"` means the scene places every light there is,
            // so this adds none. `"default"` — what every scene said before the
            // key existed, by saying nothing — keeps the engine's own light:
            // a 3D scene is lit, because nothing in this engine emitted light
            // and a `native` material — the glTF's own PBR, which a document
            // asks for by name — renders as a near-black silhouette without
            // one. Measured on the chest board: its two `native` models came
            // out #2b2b2b.
            //
            // The sun is the default the document does not have to ask for: a
            // scene may still place its own. Interface scenes never see it (they
            // are `Camera2d`), and an unlit material — which is what
            // `holographic` and a bare `color` are — ignores it.
            //
            // The numbers are small on purpose. A scene renders with
            // `Tonemapping::None` (the document's colour is the screen's colour),
            // so there is no curve to roll off a bright surface: a "sunlight"
            // 9,000 lux lit this scene's `native` models to pure white (#ffffff),
            // which is as useless as the black they were before. Measured across
            // three values — 800 gives 103/255, 1,500 gives 130/255, 9,000 clips
            // to 255 — and 1,500 is the one that leaves a lit grey surface
            // readable with room above it.
            if camera.lights == LightsSpec::Default {
                world.spawn((
                    DirectionalLight {
                        illuminance: 1_500.0,
                        ..Default::default()
                    },
                    Transform::from_xyz(3.0, 8.0, 5.0).looking_at(Vec3::ZERO, Vec3::Y),
                ));
                world.spawn(AmbientLight {
                    color: bevy::prelude::Color::WHITE,
                    brightness: 80.0,
                    ..Default::default()
                });
            } else {
                // Bevy's `LightPlugin` inserts a *global* ambient light — 80
                // by default — and the PBR shader reads that unless the camera
                // itself carries an `AmbientLight`; an `AmbientLight` placed
                // anywhere else does not replace it. So a scene that places
                // its own lights still gets this one unless it is turned off
                // here, and its `light.ambient` (which writes this same slot)
                // could never be seen under it. Measured: with the default left
                // standing and an exposure of 1.15, every machine of the chest
                // board rendered pure white whatever the scene's own lights
                // said — and identically with no light in the scene at all.
                world.insert_resource(GlobalAmbientLight::NONE);
            }
            // The document's skybox: the images load asynchronously, so the
            // camera stays as it is and a `SkyboxPending` entity remembers
            // what to mount on it once they are in (`finish_skyboxes`).
            if let Some(spec) = camera.skybox.clone() {
                skybox::start_skybox(world, camera_entity, &spec);
            }
        }
    }
}

/// Mounts every `[[cameras]]` entry: a camera of its own, drawing the same
/// world from where the document puts it into an image the scene can sample
/// by name — the offscreen view a mirror, a portal or a post chain needs.
///
/// Each image starts at the document's `width` x `height`; Bevy keeps it at
/// the camera's viewport size from there, so the image and the view never
/// disagree. ONE camera is special: when a `RenderInto` target is named and
/// the scene declares `midori_target` (the camera `render --target <id>`
/// asked for), that camera draws into the target the still is read from
/// instead of an image of its own — so the offscreen view is what the file
/// holds, at the entry's own `width` x `height`, with no second read path.
/// The camera clears to the scene's own background colour and
/// takes the MAIN camera's tone mapping, exposure and fog — it looks at the
/// same world under the same light, and a mirror that tone mapped
/// differently from the room it hangs in would be a lie — unless the entry
/// says its own. The global ambient is a world-level resource the main
/// camera already settled; this system does not touch it.
fn spawn_offscreen_cameras(world: &mut World) {
    let Some(scene) = world.get_resource::<LoadedScene>() else {
        return;
    };
    let document = scene.0.clone();
    if document.cameras.is_empty() {
        return;
    }
    let clear = match clear_color(&document) {
        ClearColorConfig::Custom(color) => color,
        _ => bevy::color::Color::BLACK,
    };
    let main = document.camera.as_ref();
    let fallback_tonemapping = main.and_then(|c| c.tonemapping);
    let fallback_exposure = main.and_then(|c| c.exposure);
    let fallback_fog = main.and_then(|c| c.fog.as_ref());
    let mut handles = OffscreenImages::default();
    let shared = world
        .get_resource::<RenderInto>()
        .map(|into| into.0.clone());
    // The MAIN camera's view is an image too — what a post chain reads. It
    // is the still's own image in a headless render; in a window there is
    // none to name and `image = "main"` finds nothing (the dress leaves the
    // model its ordinary look). A screen showing the main view lives on
    // render layer 1 and the main camera draws layer 0 only, so it never
    // shows itself.
    if let Some(main_view) = shared.clone() {
        handles.0.insert("main".into(), main_view);
    }
    for spec in &document.cameras {
        // Every offscreen camera draws into an image of its own — the still's
        // image stays the MAIN camera's, because a screen showing the main
        // view (`image = "main"`) reads it while the still is being taken
        // from an offscreen one. `render --target <id>` reads this camera's
        // image back through `OffscreenImages`; nothing is shared.
        let handle = world
            .get_resource_mut::<bevy::asset::Assets<bevy::image::Image>>()
            .map(|mut images| {
                // The same target texture the headless still draws into;
                // kept in both worlds so `render --target <id>` can read the
                // pixels back.
                let mut image = bevy::image::Image::new_target_texture(
                    spec.width.max(1),
                    spec.height.max(1),
                    bevy::render::render_resource::TextureFormat::Rgba8Unorm,
                    Some(bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb),
                );
                image.asset_usage = bevy::asset::RenderAssetUsages::MAIN_WORLD
                    | bevy::asset::RenderAssetUsages::RENDER_WORLD;
                images.add(image)
            });
        let Some(handle) = handle else {
            error!(
                "offscreen camera `{}`: no image library to draw into",
                spec.id
            );
            return;
        };
        let tonemapping = match spec.tonemapping.or(fallback_tonemapping) {
            Some(midori_scene::TonemappingSpec::Aces) => Tonemapping::AcesFitted,
            Some(midori_scene::TonemappingSpec::Reinhard) => Tonemapping::Reinhard,
            Some(midori_scene::TonemappingSpec::None) | None => Tonemapping::None,
        };
        let mut entity = world.spawn((
            Camera3d::default(),
            Camera {
                clear_color: ClearColorConfig::Custom(clear),
                // After the main camera (order 0): a screen showing the main
                // view then reads the image the main camera drew THIS frame,
                // not the empty one the frame began with. Cameras of one
                // order are ambiguous when they share a target; these never
                // share, and the order is what sequences them.
                order: 1,
                ..Default::default()
            },
            match spec.projection {
                midori_scene::ProjectionSpec::Perspective => {
                    Projection::Perspective(PerspectiveProjection {
                        fov: spec.fov.to_radians(),
                        near: 0.05,
                        far: 5_000.0,
                        ..Default::default()
                    })
                }
                midori_scene::ProjectionSpec::Orthographic {
                    frustum_height,
                    near,
                    far,
                } => Projection::Orthographic(bevy::camera::OrthographicProjection {
                    scaling_mode: bevy::camera::ScalingMode::FixedVertical {
                        viewport_height: frustum_height,
                    },
                    near,
                    far,
                    ..bevy::camera::OrthographicProjection::default_3d()
                }),
            },
            Transform::from_translation(Vec3::from_array(spec.position))
                .looking_at(Vec3::from_array(spec.look_at), Vec3::Y),
            tonemapping,
            DebandDither::Disabled,
            OffscreenCamera(spec.id.clone()),
            bevy::camera::RenderTarget::Image(handle.clone().into()),
            // The document's layers, or every layer the scene uses: an
            // offscreen camera is the one that LOOKS AT screens, so unlike
            // the main camera it must not be shut out of any by default.
            match &spec.layers {
                Some(layers) => {
                    let layers: Vec<usize> = layers.iter().map(|&l| l as usize).collect();
                    bevy::camera::visibility::RenderLayers::from_layers(&layers)
                }
                None => bevy::camera::visibility::RenderLayers::from_layers(&[0, 1]),
            },
        ));
        if let Some(exposure) = spec.exposure.or(fallback_exposure) {
            entity.insert(Exposure {
                ev100: -(exposure * 1.2).log2(),
            });
        }
        if let Some(distance) = spec.fog.as_ref().or(fallback_fog).and_then(distance_fog) {
            entity.insert(distance);
        }
        // The captured camera's image goes straight onto the capture resource,
        // so the caller's still can be re-pointed at it without a second
        // lookup — and without ordering its own Startup system after this one.
        if world
            .get_resource::<CaptureCamera>()
            .is_some_and(|capture| capture.id == spec.id)
        {
            world.resource_mut::<CaptureCamera>().image = Some(handle.clone());
        }
        handles.0.insert(spec.id.clone(), handle);
    }
    world.insert_resource(handles);
}

/// The document's fog as Bevy's own `DistanceFog`, or `None` when the spec is
/// malformed (which `validate` reports before any of this runs).
fn distance_fog(fog: &midori_scene::FogSpec) -> Option<bevy::pbr::DistanceFog> {
    if !fog.is_well_formed() {
        return None;
    }
    let color = midori_plugin::values::ColorSpec::parse(fog.color())
        .map(|spec| spec.color())
        .unwrap_or(bevy::color::Color::WHITE);
    let falloff = match fog {
        midori_scene::FogSpec::Linear { near, far, .. } => bevy::pbr::FogFalloff::Linear {
            start: *near,
            end: *far,
        },
        midori_scene::FogSpec::Exponential { density, .. } => {
            bevy::pbr::FogFalloff::ExponentialSquared { density: *density }
        }
    };
    Some(bevy::pbr::DistanceFog {
        color,
        directional_light_color: bevy::color::Color::NONE,
        directional_light_exponent: 1.0,
        falloff,
    })
}

fn mount_loaded_scene(world: &mut World) {
    let scene = world.resource::<LoadedScene>().0.clone();
    let registry = world.resource::<ScenePlugins>().0.clone();
    let (_root, report) = mount_into_world(world, &scene, &registry);
    world.insert_resource(report.clone());
    for issue in &report.issues {
        error!("scene `{}`: {issue}", scene.id);
    }
    if !report.is_clean() {
        let failed = report.issues.len();
        error!(
            "scene `{}`: {failed} issue(s); the node(s) concerned were not mounted",
            scene.id
        );
    }
}

/// The reference of the node entity `id` in `world`, if the node mounted.
pub fn node_ref<'w>(world: &'w World, id: &str) -> Option<&'w SceneNodeRef> {
    world
        .resource::<SceneNodes>()
        .0
        .get(id)
        .and_then(|entity| world.get_entity(*entity).ok())
        .and_then(|entity| entity.get::<SceneNodeRef>())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use bevy::color::Color;
    use bevy::color::Srgba;
    use bevy::ecs::resource::IsResource;
    use midori_plugin::{
        MountCtx, MountError, PluginManifest, SceneParent, ScenePlugin, bundled_manifest,
    };
    use midori_plugin_ui::UiPlugin;

    use super::*;

    // `r##` because the scene text itself contains `"#0b1020"`, which would
    // close an `r#"…"#` string early.
    const SCENE: &str = r##"
schema = 1
id = "demo"
[window]
title = "Demo"
width = 800
height = 600
background = "#0b1020"

[[nodes]]
id = "root"
kind = "ui.node"
[nodes.config]
direction = "column"
  [[nodes.children]]
  id = "title"
  kind = "ui.text"
  [nodes.children.config]
  text = "Demo"
"##;

    fn registry() -> PluginRegistry {
        let mut registry = PluginRegistry::empty();
        registry.register(UiPlugin::new()).unwrap();
        registry
    }

    fn parsed(text: &str) -> SceneDocument {
        SceneDocument::from_text(text).unwrap()
    }

    #[test]
    fn a_clean_scene_mounts_under_a_scene_root() {
        let scene = parsed(SCENE);
        let mut world = World::new();
        let (root, report) = mount_into_world(&mut world, &scene, &registry());

        assert!(report.is_clean(), "{:?}", report.issues);
        assert_eq!(
            world.resource::<SceneNodes>().0.len(),
            2,
            "root and title are the only nodes"
        );
        // `root` is an interface node written at the top level: Bevy only lays
        // out a UI node with no parent, so it is mounted beside the scene
        // root, and the document's hierarchy is what links it back.
        let root_node = world.resource::<SceneNodes>().0["root"];
        assert!(world.entity(root_node).get::<ChildOf>().is_none());
        assert_eq!(
            world.entity(root_node).get::<SceneParent>().unwrap().entity,
            root
        );
        // Its child is an interface node under an interface node: attached.
        let title = world.resource::<SceneNodes>().0["title"];
        assert_eq!(
            world.entity(title).get::<ChildOf>().unwrap().parent(),
            root_node
        );
        let marker = world.entity(root).get::<SceneRoot>().unwrap();
        assert_eq!(marker.scene_id, "demo");
        assert_eq!(
            node_ref(&world, "title").map(|r| r.kind.as_str()),
            Some("ui.text")
        );
        assert_eq!(node_ref(&world, "missing"), None);
    }

    #[test]
    fn a_mounted_scene_keeps_every_node_component() {
        let scene = parsed(SCENE);
        let mut world = World::new();
        let (_root, _report) = mount_into_world(&mut world, &scene, &registry());
        let nodes = &world.resource::<SceneNodes>().0;
        assert!(
            world
                .entity(nodes["root"])
                .get::<bevy::ui::Node>()
                .is_some()
        );
        assert!(
            world
                .entity(nodes["title"])
                .get::<bevy::ui::prelude::Text>()
                .is_some()
        );
    }

    #[test]
    fn plugin_problems_become_report_issues() {
        let scene = parsed(&SCENE.replacen("text = \"Demo\"", "text = \"Demo\"\nsize = -1", 1));
        let (_root, report) = mount_into_world(&mut world(), &scene, &registry());
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].node_id.as_deref(), Some("title"));
        assert_eq!(report.issues[0].message, "`size` must be a positive number");

        let scene = parsed(&SCENE.replacen("kind = \"ui.text\"", "kind = \"ui.missing\"", 1));
        let (_root, report) = mount_into_world(&mut world(), &scene, &registry());
        assert_eq!(
            report.issues[0].message,
            "no plugin provides kind `ui.missing` (available: ui.node, ui.text)"
        );
    }

    fn world() -> World {
        World::new()
    }

    #[test]
    fn a_bad_window_background_is_reported_and_the_default_clear_kept() {
        let scene = parsed(&SCENE.replacen("\"#0b1020\"", "\"midnight\"", 1));
        let (_root, report) = mount_into_world(&mut world(), &scene, &registry());
        let message = &report.issues[0].message;
        assert!(
            message.starts_with(
                "window background `midnight` is not a CSS-style hex color such as `#0b1020`: "
            ),
            "{message}"
        );
        assert_eq!(report.issues[0].node_id, None);
        assert!(matches!(clear_color(&scene), ClearColorConfig::Default));
    }

    #[test]
    fn a_document_that_breaks_the_envelope_is_never_mounted_however_it_arrives() {
        // Nothing calls this after checking the document first: the check is
        // made here, for every caller.
        let scene = parsed(&SCENE.replacen("id = \"title\"", "id = \"root\"", 1));
        let mut world = World::new();
        let (root, report) = mount_into_world(&mut world, &scene, &registry());
        assert_eq!(report.issues.len(), 1);
        assert!(report.issues[0].message.contains("used more than once"));
        assert!(world.resource::<SceneNodes>().0.is_empty());
        let mut references = world.query::<&SceneNodeRef>();
        assert_eq!(references.iter(&world).count(), 0);
        assert!(
            world
                .entity(root)
                .get::<SceneRoot>()
                .is_some_and(|marker| marker.scene_id == "demo")
        );
    }

    #[test]
    fn the_window_background_accepts_what_a_node_color_accepts() {
        // Same parser, same answer: surrounding blanks and the short form
        // are fine for both, and a bad one names the reason.
        let spaced = parsed(&SCENE.replacen("\"#0b1020\"", "\"  #0b1020 \"", 1));
        assert!(
            mount_text(&spaced).1.is_clean(),
            "{:?}",
            mount_text(&spaced).1
        );
        match clear_color(&spaced) {
            ClearColorConfig::Custom(color) => {
                assert_eq!(color, Srgba::hex("#0b1020").unwrap().into());
            }
            other => panic!("expected a custom clear color, got {other:?}"),
        }
        let short = parsed(&SCENE.replacen("\"#0b1020\"", "\"#abc\"", 1));
        assert!(mount_text(&short).1.is_clean());
        let bad = parsed(&SCENE.replacen("\"#0b1020\"", "\"#GGG\"", 1));
        let (_, report) = mount_text(&bad);
        assert_eq!(report.issues.len(), 1);
        assert!(
            report.issues[0].message.contains("`#GGG`"),
            "{}",
            report.issues[0].message
        );
    }

    fn mount_text(scene: &SceneDocument) -> (World, SceneReport) {
        let mut world = World::new();
        let (_root, report) = mount_into_world(&mut world, scene, &registry());
        (world, report)
    }

    #[test]
    fn validate_runs_the_envelope_rules_before_mounting() {
        let scene = parsed(&SCENE.replacen("id = \"title\"", "id = \"root\"", 1));
        let report = validate(&scene, &registry());
        assert_eq!(report.issues.len(), 1);
        assert!(report.issues[0].message.contains("used more than once"));
    }

    #[test]
    fn the_window_follows_the_scene() {
        let scene = parsed(SCENE);
        let plugin = window_plugin(&scene);
        let window = plugin.primary_window.unwrap();
        assert_eq!(window.title, "Demo");
        assert_eq!(
            (window.resolution.width(), window.resolution.height()),
            (800.0, 600.0)
        );
        assert_eq!(window.resolution.scale_factor(), 1.0);
        assert!(window.resizable);

        let bare = parsed("schema = 1\nid = \"bare\"\n[[nodes]]\nid = \"n\"\nkind = \"ui.node\"\n");
        let window = window_plugin(&bare).primary_window.unwrap();
        assert_eq!(window.title, "bare");
        assert_eq!(
            (window.resolution.width(), window.resolution.height()),
            (1280.0, 720.0)
        );
        assert!(matches!(clear_color(&bare), ClearColorConfig::Default));
        // `ClearColorConfig` has no `PartialEq`, so the color is matched out.
        match clear_color(&scene) {
            ClearColorConfig::Custom(color) => {
                let expected: Color = Srgba::hex("#0b1020").unwrap().into();
                assert_eq!(color, expected);
            }
            other => panic!("expected a custom clear color, got {other:?}"),
        }
    }

    #[test]
    fn the_plugin_mounts_the_scene_and_a_camera_on_startup() {
        let scene = parsed(SCENE);
        let mut app = App::new();
        app.add_plugins(MidoriPlugin::new(scene, registry()));
        assert!(app.world().get_resource::<SceneReport>().is_none());

        app.update();

        let world = app.world_mut();
        assert!(world.resource::<SceneReport>().is_clean());
        assert_eq!(world.resource::<LoadedScene>().0.id, "demo");
        assert_eq!(world.resource::<ScenePlugins>().0.len(), 1);
        let mut roots = world.query::<&SceneRoot>();
        assert_eq!(roots.iter(world).count(), 1);
        let mut cameras = world.query::<&Camera2d>();
        assert_eq!(cameras.iter(world).count(), 1);
        let mut camera_query = world.query::<&Camera>();
        let camera = camera_query.single(world).unwrap();
        match camera.clear_color {
            ClearColorConfig::Custom(color) => {
                assert_eq!(color, Srgba::hex("#0b1020").unwrap().into());
            }
            other => panic!("expected a custom clear color, got {other:?}"),
        }
        assert_eq!(world.resource::<SceneNodes>().0.len(), 2);
    }

    #[test]
    fn shared_scene_and_registry_are_accepted() {
        let scene = Arc::new(parsed(SCENE));
        let registry = Arc::new(registry());
        let mut app = App::new();
        app.add_plugins(MidoriPlugin::shared(scene.clone(), registry.clone()));
        app.update();
        assert!(Arc::ptr_eq(
            &app.world().resource::<LoadedScene>().0,
            &scene
        ));
        assert!(app.world().resource::<SceneReport>().is_clean());
    }

    /// How many entities the world holds that are not its resources.
    ///
    /// In Bevy a resource is an entity too (`IsResource`, and the resource
    /// itself): `insert_resource` spawns one, and `mount_into_world` inserts
    /// `SceneNodes`. Counting every entity therefore counts the book-keeping
    /// and not only the scene. (`Entities::len` is not the answer either: it
    /// counts allocated indices, freed ones included until the next flush.)
    fn bodies(world: &World) -> usize {
        world
            .iter_entities()
            .filter(|entity| !entity.contains::<IsResource>())
            .count()
    }

    #[test]
    fn unmounting_takes_the_whole_scene_out_and_nothing_else() {
        // Something that is not the scene's must stay: the camera.
        let scene = parsed(SCENE);
        let mut world = World::new();
        let camera = world.spawn(Camera2d).id();
        let outside = bodies(&world);
        mount_into_world(&mut world, &scene, &registry());
        assert!(bodies(&world) > outside, "the scene added entities");

        let taken = unmount_scene(&mut world);

        // The scene root, and the lifted UI root with its child under it: the
        // child went with its parent, so it is not counted a second time.
        assert_eq!(taken, 2, "the scene root and the lifted UI root");
        assert_eq!(bodies(&world), outside, "nothing of the scene is left");
        assert!(
            world.entities().contains(camera),
            "what is not the scene's stays"
        );
        assert_eq!(world.resource::<SceneNodes>().0.len(), 0);
        let mut markers = world.query::<&SceneNodeRef>();
        assert_eq!(markers.iter(&world).count(), 0);
        let mut roots = world.query::<&SceneRoot>();
        assert_eq!(roots.iter(&world).count(), 0);
        assert!(node_ref(&world, "root").is_none());

        // Taking out what is not there is nothing, and says so.
        assert_eq!(unmount_scene(&mut world), 0);
        assert_eq!(bodies(&world), outside);
    }

    #[test]
    fn remounting_shows_the_new_document_as_a_fresh_start_would() {
        let mut world = World::new();
        let before = bodies(&world);
        let (_root, first) = mount_into_world(&mut world, &parsed(SCENE), &registry());
        assert!(first.is_clean());

        // A different document: one more object, and a broken one.
        let edited = parsed(&SCENE.replacen(
            "text = \"Demo\"",
            "text = \"Edited\"\nsize = -1\n\n  [[nodes.children]]\n  id = \"caption\"\n  kind = \"ui.text\"\n  [nodes.children.config]\n  text = \"new\"",
            1,
        ));
        let (root, report) = remount_into_world(&mut world, &edited, &registry());

        assert!(
            world.entity(root).get::<SceneRoot>().is_some(),
            "a scene root is there, and it is the new mount's"
        );
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].node_id.as_deref(), Some("title"));
        let nodes = &world.resource::<SceneNodes>().0;
        assert_eq!(nodes.len(), 2, "{nodes:?}");
        assert!(
            nodes.contains_key("caption"),
            "the object that was added is there"
        );
        assert!(node_ref(&world, "caption").is_some());
        // Exactly one scene, not two: the old entities did not survive.
        let mut markers = world.query::<&SceneNodeRef>();
        assert_eq!(markers.iter(&world).count(), 2);
        let mut roots = world.query::<&SceneRoot>();
        assert_eq!(roots.iter(&world).count(), 1);
        // No leak: a mount, an unmount and a mount again occupy what one
        // mount of the larger scene does, and nothing more.
        let mut fresh = World::new();
        mount_into_world(&mut fresh, &edited, &registry());
        assert_eq!(
            bodies(&world) - before,
            bodies(&fresh),
            "remounting leaves nothing of the old scene behind"
        );
    }

    #[test]
    fn a_failing_scene_still_starts_and_reports() {
        let scene = parsed(&SCENE.replacen("kind = \"ui.text\"", "kind = \"nope.nope\"", 1));
        let mut app = App::new();
        app.add_plugins(MidoriPlugin::new(scene, registry()));
        app.update();
        let world = app.world_mut();
        let report = world.resource::<SceneReport>();
        assert!(!report.is_clean());
        assert_eq!(report.issues[0].node_id.as_deref(), Some("title"));
        // The rest of the scene is up.
        assert_eq!(world.resource::<SceneNodes>().0.len(), 1);
        let mut cameras = world.query::<&Camera2d>();
        assert_eq!(cameras.iter(world).count(), 1);
    }
    // ---- showing an edited scene --------------------------------------------

    /// What the plugin below leaves on a node, and so what says whether the
    /// node was changed where it stood or mounted again.
    #[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
    struct Probe(&'static str);

    /// Marks the entity a plugin spawned under its node.
    #[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
    struct Owned;

    const BLOCKS: &str = "id = \"blocks\"\nversion = \"0.1.0\"\nprovider = \"test\"\nform = \"scene.native\"\n\
[[scene.kinds]]\nkind = \"block.thing\"\nsummary = \"A thing.\"\n\
[[scene.kinds]]\nkind = \"block.other\"\nsummary = \"Another thing.\"\n";

    /// How a plugin answers when asked to change a node in place.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Answer {
        /// It can, and does.
        InPlace,
        /// It cannot.
        Again,
        /// What is asked for cannot be shown at all.
        Refuse,
    }

    /// A plugin of this test's own: a world-space kind that "renders" by
    /// marking the node, and answers a refresh as told.
    struct Blocks {
        manifest: PluginManifest,
        answer: Answer,
    }

    impl ScenePlugin for Blocks {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }

        fn mount(&self, _node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
            ctx.insert(Probe("mounted"));
            ctx.with_children(|children| {
                children.spawn(Owned);
            });
            Ok(())
        }

        fn refresh(
            &self,
            _was: &SceneNode,
            now: &SceneNode,
            ctx: &mut RefreshCtx<'_, '_>,
        ) -> Result<Refreshed, MountError> {
            match self.answer {
                Answer::InPlace => {
                    ctx.insert(Probe("refreshed"));
                    Ok(Refreshed::Applied)
                }
                Answer::Again => Ok(Refreshed::NeedsMount),
                Answer::Refuse => Err(MountError::config(now, "this cannot be changed")),
            }
        }
    }

    /// Three world-space things in a row, the middle one with a child.
    const THINGS: &str = "schema = 1\nid = \"things\"\n\n\
[[nodes]]\nid = \"a\"\nkind = \"block.thing\"\n[nodes.transform]\nx = -1.0\n[nodes.config]\ncolor = \"#000000\"\n\n\
[[nodes]]\nid = \"b\"\nkind = \"block.thing\"\n[nodes.config]\ncolor = \"#000000\"\n\n\
  [[nodes.children]]\n  id = \"c\"\n  kind = \"block.thing\"\n  [nodes.children.transform]\n  x = 0.5\n  [nodes.children.config]\n  color = \"#000000\"\n";

    fn blocks(answer: Answer) -> PluginRegistry {
        let mut registry = PluginRegistry::empty();
        registry
            .register(Blocks {
                manifest: bundled_manifest(BLOCKS),
                answer,
            })
            .unwrap();
        registry
    }

    /// A world showing `scene`, the way an application shows one: the
    /// document is a resource too (`LoadedScene`, which the plugin inserts
    /// and a bare `mount_into_world` does not), because that is what the
    /// window is reconciled against.
    fn showing(scene: &str, registry: &PluginRegistry) -> World {
        let mut world = World::new();
        let scene = parsed(scene);
        world.insert_resource(LoadedScene(Arc::new(scene.clone())));
        mount_into_world(&mut world, &scene, registry);
        world
    }

    fn where_it_is(world: &World, id: &str) -> Option<Entity> {
        world.resource::<SceneNodes>().0.get(id).copied()
    }

    fn probe_of(world: &World, id: &str) -> Option<Probe> {
        where_it_is(world, id).and_then(|entity| world.get::<Probe>(entity).copied())
    }

    fn owned_under(world: &World, id: &str) -> Option<Entity> {
        let node = where_it_is(world, id)?;
        world
            .get_entity(node)
            .ok()?
            .get::<Children>()?
            .iter()
            .find(|child| world.get::<Owned>(*child).is_some())
    }

    fn scene_children(world: &World, parent: Entity) -> Vec<&str> {
        let by_entity: BTreeMap<Entity, &str> = world
            .resource::<SceneNodes>()
            .0
            .iter()
            .map(|(id, entity)| (*entity, id.as_str()))
            .collect();
        world
            .get_entity(parent)
            .ok()
            .and_then(|parent| parent.get::<Children>())
            .map(|children| {
                children
                    .iter()
                    .filter_map(|child| by_entity.get(&child).copied())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn root_of(world: &World) -> Entity {
        world
            .iter_entities()
            .find(|entity| entity.contains::<SceneRoot>())
            .map(|entity| entity.id())
            .unwrap()
    }

    #[test]
    fn an_edit_that_moves_an_object_sets_its_transform_and_touches_nothing_else() {
        let mut world = showing(THINGS, &blocks(Answer::Again));
        let before = world.resource::<SceneNodes>().0.clone();
        let c = before["c"];

        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&THINGS.replacen("x = 0.5", "x = 2.5", 1)),
            &blocks(Answer::Again),
        );

        assert!(report.is_clean(), "{:?}", report.issues);
        assert_eq!(
            done,
            Reconciled {
                kept: 2,
                refreshed: 1,
                remounted: 0,
                removed: 0,
            }
        );
        // Same entities, everywhere; and only the moved one moved.
        assert_eq!(world.resource::<SceneNodes>().0, before);
        assert_eq!(world.get::<Transform>(c).unwrap().translation.x, 2.5);
        assert_eq!(
            world.get::<Transform>(before["a"]).unwrap().translation.x,
            -1.0
        );
        // Not the plugin's to do: it was not asked, and said "Again" anyway.
        assert_eq!(probe_of(&world, "c"), Some(Probe("mounted")));
        assert_eq!(
            world
                .resource::<LoadedScene>()
                .0
                .find("c")
                .unwrap()
                .transform
                .unwrap()
                .x,
            2.5
        );
    }

    #[test]
    fn an_object_whose_place_is_no_longer_written_stands_at_the_origin_again() {
        let mut world = showing(THINGS, &blocks(Answer::InPlace));
        let c = world.resource::<SceneNodes>().0["c"];
        // `c` loses its `[transform]` altogether: a world node still has a
        // transform, the unit one, as a node written without one always does.
        let (done, _) = reconcile_into_world(
            &mut world,
            &parsed(&THINGS.replacen("  [nodes.children.transform]\n  x = 0.5\n", "", 1)),
            &blocks(Answer::InPlace),
        );
        assert_eq!(done.refreshed, 1);
        assert_eq!(*world.get::<Transform>(c).unwrap(), Transform::default());
    }

    #[test]
    fn a_changed_configuration_is_asked_of_the_plugin_where_the_node_stands() {
        let mut world = showing(THINGS, &blocks(Answer::InPlace));
        let before = world.resource::<SceneNodes>().0.clone();
        let owned = owned_under(&world, "b");

        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&THINGS.replacen(
                "id = \"b\"\nkind = \"block.thing\"\n[nodes.config]\ncolor = \"#000000\"",
                "id = \"b\"\nkind = \"block.thing\"\n[nodes.config]\ncolor = \"#ffffff\"",
                1,
            )),
            &blocks(Answer::InPlace),
        );

        assert!(report.is_clean());
        assert_eq!(done.refreshed, 1);
        assert_eq!(done.kept, 2);
        assert_eq!(
            world.resource::<SceneNodes>().0,
            before,
            "the entity is the node's to keep"
        );
        assert_eq!(probe_of(&world, "b"), Some(Probe("refreshed")));
        // What the plugin had spawned under the node survived too.
        assert_eq!(owned_under(&world, "b"), owned);
        assert_eq!(probe_of(&world, "a"), Some(Probe("mounted")));
    }

    #[test]
    fn a_plugin_that_cannot_change_in_place_has_its_node_mounted_again_where_it_stood() {
        let mut world = showing(THINGS, &blocks(Answer::Again));
        let before = world.resource::<SceneNodes>().0.clone();
        let old_owned = owned_under(&world, "a");
        let parent = root_of(&world);
        // The first of the two roots changes, so "mounted again" has to put it
        // back first: a node mounted again goes to the end of its parent's
        // children, and the order is part of what the document says.
        assert_eq!(scene_children(&world, parent), ["a", "b"]);

        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&THINGS.replacen(
                "id = \"a\"\nkind = \"block.thing\"\n[nodes.transform]\nx = -1.0\n[nodes.config]\ncolor = \"#000000\"",
                "id = \"a\"\nkind = \"block.thing\"\n[nodes.transform]\nx = -1.0\n[nodes.config]\ncolor = \"#ffffff\"",
                1,
            )),
            &blocks(Answer::Again),
        );

        assert!(report.is_clean());
        assert_eq!(
            (done.kept, done.refreshed, done.remounted, done.removed),
            (2, 0, 1, 0),
            "the node changed; the other root and the child under it were kept"
        );
        let after = world.resource::<SceneNodes>().0.clone();
        assert_eq!(after["b"], before["b"], "the sibling kept its entity");
        assert_ne!(after["a"], before["a"], "the node was mounted again");
        assert!(
            world.get_entity(before["a"]).is_err(),
            "the old node is gone"
        );
        assert!(
            world.get_entity(old_owned.unwrap()).is_err(),
            "with what was spawned under it"
        );
        assert_eq!(probe_of(&world, "a"), Some(Probe("mounted")));
        // What the plugin spawned under the node again is new too.
        let owned_again = owned_under(&world, "a");
        assert!(
            owned_again.is_some() && owned_again != old_owned,
            "{owned_again:?}"
        );
        // Back where it stood among its siblings — first, and not appended.
        assert_eq!(scene_children(&world, parent), ["a", "b"]);
        // Exactly one scene.
        let mut markers = world.query_filtered::<Entity, With<SceneNodeRef>>();
        assert_eq!(markers.iter(&world).count(), 3);
        assert_eq!(
            bodies(&world),
            bodies(&showing(THINGS, &blocks(Answer::Again)))
        );
    }

    #[test]
    fn a_plugin_that_refuses_the_new_configuration_loses_its_node_and_it_is_reported() {
        let mut world = showing(THINGS, &blocks(Answer::Refuse));
        let before = world.resource::<SceneNodes>().0.clone();

        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&THINGS.replacen(
                "id = \"b\"\nkind = \"block.thing\"\n[nodes.config]\ncolor = \"#000000\"",
                "id = \"b\"\nkind = \"block.thing\"\n[nodes.config]\ncolor = \"#ffffff\"",
                1,
            )),
            &blocks(Answer::Refuse),
        );

        assert_eq!(
            (done.kept, done.refreshed, done.remounted, done.removed),
            (1, 0, 0, 2),
            "the node and the child written under it"
        );
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].node_id.as_deref(), Some("b"));
        assert!(
            report.issues[0].message.contains("this cannot be changed"),
            "{}",
            report.issues[0].message
        );
        let after = world.resource::<SceneNodes>().0.clone();
        assert_eq!(after.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(after["a"], before["a"]);
        assert!(world.get_entity(before["b"]).is_err());
    }

    #[test]
    fn an_object_added_or_removed_under_the_scene_root_leaves_the_others_alone() {
        let extra = "\n\n[[nodes]]\nid = \"d\"\nkind = \"block.thing\"\n[nodes.config]\ncolor = \"#0000ff\"\n";
        let mut world = showing(THINGS, &blocks(Answer::InPlace));
        let before = world.resource::<SceneNodes>().0.clone();

        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&format!("{THINGS}{extra}")),
            &blocks(Answer::InPlace),
        );
        assert!(report.is_clean());
        assert_eq!(
            (done.kept, done.refreshed, done.remounted, done.removed),
            (3, 0, 1, 0)
        );
        let after = world.resource::<SceneNodes>().0.clone();
        for (id, entity) in &before {
            assert_eq!(after[id], *entity, "{id} kept its entity");
        }
        assert_eq!(probe_of(&world, "d"), Some(Probe("mounted")));
        assert_eq!(scene_children(&world, root_of(&world)), ["a", "b", "d"]);

        // And gone again.
        let added = world.resource::<SceneNodes>().0.clone();
        let (done, report) =
            reconcile_into_world(&mut world, &parsed(THINGS), &blocks(Answer::InPlace));
        assert!(report.is_clean());
        assert_eq!(
            (done.kept, done.refreshed, done.remounted, done.removed),
            (3, 0, 0, 1)
        );
        let after = world.resource::<SceneNodes>().0.clone();
        assert_eq!(after, before);
        assert!(
            world.get_entity(added["d"]).is_err(),
            "the one that is gone is gone"
        );
        assert_eq!(
            bodies(&world),
            bodies(&showing(THINGS, &blocks(Answer::InPlace)))
        );
    }

    #[test]
    fn a_node_that_changes_kind_is_mounted_again() {
        // Not something the ten verbs can ask for — a kind is structure — but
        // a reloaded document can, and a plugin cannot be asked to re-read its
        // own configuration as another kind's.
        let mut world = showing(THINGS, &blocks(Answer::InPlace));
        let before = world.resource::<SceneNodes>().0.clone();
        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&THINGS.replacen(
                "id = \"b\"\nkind = \"block.thing\"",
                "id = \"b\"\nkind = \"block.other\"",
                1,
            )),
            &blocks(Answer::InPlace),
        );
        assert!(report.is_clean(), "{:?}", report.issues);
        assert_eq!(done.remounted, 2, "the node and the child written under it");
        assert_eq!(done.refreshed, 0, "a new kind is not a change in place");
        let after = world.resource::<SceneNodes>().0.clone();
        assert_ne!(after["b"], before["b"]);
        assert_ne!(after["c"], before["c"]);
        assert_eq!(after["a"], before["a"]);
        assert_eq!(probe_of(&world, "b"), Some(Probe("mounted")));
    }

    #[test]
    fn a_change_deeper_in_the_tree_reaches_the_branch_it_is_in() {
        // `c` changes its colour, and nothing above or beside it moves.
        let mut world = showing(THINGS, &blocks(Answer::InPlace));
        let before = world.resource::<SceneNodes>().0.clone();
        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&THINGS.replacen(
                "  x = 0.5\n  [nodes.children.config]\n  color = \"#000000\"",
                "  x = 0.5\n  [nodes.children.config]\n  color = \"#ffffff\"",
                1,
            )),
            &blocks(Answer::InPlace),
        );
        assert!(report.is_clean());
        assert_eq!(
            (done.kept, done.refreshed, done.remounted, done.removed),
            (2, 1, 0, 0),
            "the child changed; the two roots were kept whole"
        );
        assert_eq!(world.resource::<SceneNodes>().0, before);
        assert_eq!(probe_of(&world, "c"), Some(Probe("refreshed")));
        assert_eq!(probe_of(&world, "b"), Some(Probe("mounted")));
    }

    #[test]
    fn under_an_interface_node_a_change_among_siblings_mounts_them_all_again_in_order() {
        // Three lines of text under one container, in the document's order.
        let panel = |lines: &[&str]| {
            let mut text = String::from(
                "schema = 1\nid = \"panel\"\n\n[[nodes]]\nid = \"panel\"\nkind = \"ui.node\"\n[nodes.config]\ndirection = \"column\"\n",
            );
            for (at, line) in lines.iter().enumerate() {
                text.push_str(&format!(
                    "\n  [[nodes.children]]\n  id = \"line{at}\"\n  kind = \"ui.text\"\n  [nodes.children.config]\n  text = \"{line}\"\n"
                ));
            }
            text
        };
        let registry = registry();
        let mut world = showing(&panel(&["one", "two"]), &registry);
        let parent = where_it_is(&world, "panel").unwrap();
        let before = world.resource::<SceneNodes>().0.clone();
        assert_eq!(scene_children(&world, parent), ["line0", "line1"]);

        // A line is inserted between the two — nothing the ten verbs can ask
        // for today, and what a reloaded document can. The order is the
        // document's afterwards, which is why they are all mounted again.
        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&panel(&["one", "between", "two"])),
            &registry,
        );
        assert!(report.is_clean(), "{:?}", report.issues);
        assert_eq!(
            (done.kept, done.refreshed, done.remounted, done.removed),
            (1, 0, 3, 0),
            "the container itself was kept; its children were not"
        );
        assert_eq!(
            where_it_is(&world, "panel"),
            Some(parent),
            "the container kept its entity"
        );
        assert_eq!(
            scene_children(&world, parent),
            ["line0", "line1", "line2"],
            "in the document's order, new one in the middle"
        );
        let after = world.resource::<SceneNodes>().0.clone();
        assert_ne!(after["line0"], before["line0"]);
        assert_eq!(
            bodies(&world),
            bodies(&showing(&panel(&["one", "between", "two"]), &registry))
        );

        // A line taken out from the front, the same way.
        let (done, _) =
            reconcile_into_world(&mut world, &parsed(&panel(&["between", "two"])), &registry);
        assert_eq!(done.removed, 1, "only the one that is gone is counted gone");
        assert_eq!(done.remounted, 2);
        // The ids in this fixture are made from each line's position, so the two
        // that remain are `line0` and `line1`.
        assert_eq!(scene_children(&world, parent), ["line0", "line1"]);
    }

    #[test]
    fn a_document_that_breaks_the_envelope_is_not_reconciled_but_refused_as_at_a_start() {
        let mut world = showing(THINGS, &blocks(Answer::InPlace));
        let (done, report) = reconcile_into_world(
            &mut world,
            &parsed(&THINGS.replacen("id = \"a\"", "id = \"b\"", 1)),
            &blocks(Answer::InPlace),
        );
        assert_eq!(done, Reconciled::default());
        assert_eq!(report.issues.len(), 1);
        assert!(report.issues[0].message.contains("used more than once"));
        assert!(
            world.resource::<SceneNodes>().0.is_empty(),
            "nothing of it is mounted"
        );
    }

    #[test]
    fn a_node_that_was_refused_before_is_tried_again() {
        // `title` is refused at the start (`size` must be positive); the edit
        // repairs it; the repair is shown.
        let broken = SCENE.replacen("text = \"Demo\"", "text = \"Demo\"\nsize = -1", 1);
        let registry = registry();
        let mut world = World::new();
        world.insert_resource(LoadedScene(Arc::new(parsed(&broken))));
        let (_, report) = mount_into_world(&mut world, &parsed(&broken), &registry);
        assert_eq!(report.issues.len(), 1);
        assert!(where_it_is(&world, "title").is_none());

        let (done, report) = reconcile_into_world(&mut world, &parsed(SCENE), &registry);
        assert!(report.is_clean(), "{:?}", report.issues);
        assert_eq!(
            (done.kept, done.refreshed, done.remounted, done.removed),
            (1, 0, 1, 0)
        );
        assert!(where_it_is(&world, "title").is_some());
        assert!(node_ref(&world, "title").is_some());
    }

    #[test]
    fn reconciling_what_has_not_changed_changes_nothing() {
        let mut world = showing(THINGS, &blocks(Answer::InPlace));
        let before = world.resource::<SceneNodes>().0.clone();
        let (done, report) =
            reconcile_into_world(&mut world, &parsed(THINGS), &blocks(Answer::InPlace));
        assert!(report.is_clean());
        assert_eq!(done.kept, 3);
        assert_eq!(done.refreshed + done.remounted + done.removed, 0);
        assert_eq!(world.resource::<SceneNodes>().0, before);
    }

    // ---- what the camera is told to do with the light -----------------------

    /// A three-dimensional scene, `camera` being the whole of its `[camera]`
    /// table, with one interface node so that the scene is a scene.
    fn lit(camera: &str) -> SceneDocument {
        parsed(&format!(
            "schema = 1\nid = \"lit\"\n{camera}\n[[nodes]]\nid = \"root\"\nkind = \"ui.node\"\n"
        ))
    }

    /// Starts an application on `scene`, the way a run does, and hands back the
    /// world it made. `MidoriPlugin` is what spawns the camera, so this is the
    /// path a real run takes and not a copy of it.
    fn started(scene: SceneDocument) -> World {
        let mut app = App::new();
        app.add_plugins(MidoriPlugin::new(scene, registry()));
        app.update();
        std::mem::take(app.world_mut())
    }

    fn camera_entity(world: &mut World) -> Entity {
        let mut cameras = world.query_filtered::<Entity, With<Camera3d>>();
        let found: Vec<Entity> = cameras.iter(world).collect();
        assert_eq!(found.len(), 1, "one 3D camera: {found:?}");
        found[0]
    }

    fn directional_lights(world: &mut World) -> Vec<DirectionalLight> {
        let mut lights = world.query::<&DirectionalLight>();
        lights.iter(world).copied().collect()
    }

    fn ambient_lights(world: &mut World) -> Vec<AmbientLight> {
        let mut lights = world.query::<&AmbientLight>();
        lights.iter(world).cloned().collect()
    }

    /// The camera's own light unless the scene says it lights the world itself.
    #[test]
    fn a_scene_that_lights_itself_gets_no_engine_light_and_one_that_does_not_gets_it() {
        const CAMERA: &str =
            "[camera]\nmode = \"3d\"\nposition = [0.0, 1.0, 4.0]\nlook_at = [0.0, 0.0, 0.0]";
        // What every scene written before `lights` existed says, by saying
        // nothing about it.
        let mut world = started(lit(CAMERA));
        let sun = directional_lights(&mut world);
        assert_eq!(sun.len(), 1, "the engine's own sun is there");
        assert_eq!(sun[0].illuminance, 1_500.0);
        let fill = ambient_lights(&mut world);
        assert_eq!(fill.len(), 1, "and the ambient fill");
        assert_eq!(fill[0].brightness, 80.0);

        // Said out loud, and the same camera is drawn.
        let mut world = started(lit(&format!("{CAMERA}\nlights = \"default\"")));
        assert_eq!(directional_lights(&mut world).len(), 1);
        assert_eq!(ambient_lights(&mut world).len(), 1);
        // The global fill is left as it was: not Bevy's resource yet in this
        // bare world, and never zeroed by the engine.
        assert!(
            world
                .get_resource::<GlobalAmbientLight>()
                .is_none_or(|fill| fill.brightness != 0.0),
            "an engine-lit scene keeps the global fill"
        );

        // `"scene"`: the scene places the lights, so the engine places none.
        let mut world = started(lit(&format!("{CAMERA}\nlights = \"scene\"")));
        assert_eq!(
            directional_lights(&mut world).len(),
            0,
            "no engine sun when the scene lights itself"
        );
        assert_eq!(ambient_lights(&mut world).len(), 0, "no engine fill either");
        // …and Bevy's own fill — the global slot the shader reads, 80 by
        // default — is turned off: a scene that lights itself must not be lit
        // from behind its back. (Measured: left standing under an exposure of
        // 1.15, it rendered every machine of the chest board pure white.)
        assert_eq!(
            world.resource::<GlobalAmbientLight>().brightness,
            0.0,
            "the global fill the shader reads is off when the scene lights itself"
        );
        // The camera itself is unaffected: this is about the light, not the
        // view.
        let camera = camera_entity(&mut world);
        assert!(world.get::<Camera3d>(camera).is_some());
    }

    #[test]
    fn the_document_picks_the_tone_curve_and_what_it_says_nothing_gets_none() {
        const CAMERA: &str =
            "[camera]\nmode = \"3d\"\nposition = [0.0, 1.0, 4.0]\nlook_at = [0.0, 0.0, 0.0]";
        let tonemapping_of = |camera: &str| {
            let mut world = started(lit(camera));
            let camera = camera_entity(&mut world);
            let Some(tonemapping) = world.get::<Tonemapping>(camera).copied() else {
                panic!("the camera has a tone curve component");
            };
            assert_eq!(
                world.get::<DebandDither>(camera).copied(),
                Some(DebandDither::Disabled),
                "a tone curve never brings dithering with it"
            );
            tonemapping
        };
        // The default is what every scene had: no curve at all.
        assert_eq!(tonemapping_of(CAMERA), Tonemapping::None);
        assert_eq!(
            tonemapping_of(&format!("{CAMERA}\ntonemapping = \"none\"")),
            Tonemapping::None
        );
        assert_eq!(
            tonemapping_of(&format!("{CAMERA}\ntonemapping = \"aces\"")),
            Tonemapping::AcesFitted
        );
    }

    /// The document's exposure is a multiplier; Bevy's is an `EV100`. The
    /// camera has to carry the `EV100` that means the multiplier —
    /// `Exposure::exposure()` is `exp2(-ev100) / 1.2`, so the multiplier the
    /// scene asked for is what a renderer reads back out of it.
    #[test]
    fn the_documents_exposure_becomes_the_ev100_that_means_it() {
        const CAMERA: &str =
            "[camera]\nmode = \"3d\"\nposition = [0.0, 1.0, 4.0]\nlook_at = [0.0, 0.0, 0.0]";
        let exposure_of = |camera: &str| {
            let mut world = started(lit(camera));
            let camera = camera_entity(&mut world);
            world.get::<Exposure>(camera).copied()
        };
        // Said, and it means exactly the number the document wrote.
        for multiplier in [1.15_f32, 1.0, 2.0, 0.5, 0.25] {
            let exposure = exposure_of(&format!("{CAMERA}\nexposure = {multiplier}"))
                .unwrap_or_else(|| panic!("exposure {multiplier} reaches the camera"));
            let wanted = -(multiplier * 1.2).log2();
            assert!(
                (exposure.ev100 - wanted).abs() < 1e-6,
                "exposure {multiplier}: ev100 {} vs {wanted}",
                exposure.ev100
            );
            assert!(
                (exposure.exposure() - multiplier).abs() < 1e-5,
                "exposure {multiplier}: the renderer reads back {}",
                exposure.exposure()
            );
        }
        // Not said: no `Exposure` at all, which is Bevy's physical-camera
        // default — the camera every scene had before this key existed.
        assert_eq!(
            exposure_of(CAMERA).map(|exposure| exposure.ev100),
            None,
            "a camera that names no exposure has no `Exposure` component"
        );
    }

    /// The three-dimension keys reach a 2D camera not at all: a flat scene has
    /// no light to place and no perspective to expose.
    #[test]
    fn a_flat_scene_is_unaffected_by_the_three_dimensional_keys() {
        let scene = parsed(
            "schema = 1\nid = \"flat\"\n[camera]\ntonemapping = \"aces\"\nexposure = 2.0\n\
             lights = \"scene\"\n[[nodes]]\nid = \"root\"\nkind = \"ui.node\"\n",
        );
        let mut world = started(scene);
        assert_eq!(directional_lights(&mut world).len(), 0);
        assert_eq!(ambient_lights(&mut world).len(), 0);
        let mut flat = world.query_filtered::<(Entity, &Camera2d), With<Camera>>();
        let cameras: Vec<Entity> = flat.iter(&world).map(|(entity, _)| entity).collect();
        assert_eq!(cameras.len(), 1);
        assert_eq!(
            world
                .get::<Exposure>(cameras[0])
                .map(|exposure| exposure.ev100),
            None
        );
        assert_eq!(world.get::<Tonemapping>(cameras[0]).copied(), None);
    }
}

#[cfg(test)]
mod orbit_tests {
    use super::orbit_position;
    use midori_scene::OrbitSpec;

    fn cubes() -> OrbitSpec {
        OrbitSpec {
            radius: 5.0,
            degrees_per_second: 6.0,
            phase_degrees: 0.1,
        }
    }

    /// The path three.js draws, quirk and all: `x` and `y` both take the sine,
    /// so this is a circle in the plane `x = y`, not a ring of constant
    /// distance. The numbers are the example's own first two frames.
    #[test]
    fn the_orbit_follows_the_examples_own_placement() {
        let first = orbit_position(cubes(), 0.0);
        assert!((first.x - 0.008_726_9).abs() < 1e-6, "{first:?}");
        assert!(
            (first.y - first.x).abs() < 1e-6,
            "x and y both take the sine"
        );
        assert!((first.z - 5.0).abs() < 1e-4, "{first:?}");

        // One second on is frame 61: theta 6.1 degrees.
        let later = orbit_position(cubes(), 1.0);
        let theta = 6.1_f64.to_radians();
        assert!(
            (later.x - (5.0 * theta.sin()) as f32).abs() < 1e-5,
            "{later:?}"
        );
        assert!(
            (later.z - (5.0 * theta.cos()) as f32).abs() < 1e-5,
            "{later:?}"
        );

        // A ring of constant distance would keep |p| = 5; this path does not,
        // and that difference is what a document would notice.
        let quarter = orbit_position(cubes(), (45.0 - 0.1) / 6.0);
        let distance =
            (quarter.x * quarter.x + quarter.y * quarter.y + quarter.z * quarter.z).sqrt();
        assert!(
            (distance - 5.0).abs() > 0.5,
            "a circle in the x = y plane is not a ring: |p| = {distance}"
        );
    }
}
