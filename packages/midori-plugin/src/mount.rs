//! Mounting: turning a scene tree into entities, one plugin call per node.
//!
//! The dispatcher owns everything a node has regardless of its kind — the node
//! entity, its marker, where it hangs, its optional transform and the
//! recursion into its children — and nothing about what the node *is*. For
//! each node it finds the plugin that owns the node's kind and hands the
//! plugin the node (raw configuration included) together with a [`MountCtx`] to
//! render it with.
//!
//! # Where a node hangs
//!
//! Every kind lives in a [`Space`], declared in its plugin's manifest, and the
//! space alone decides how a node is attached to its parent:
//!
//! | node        | parent                    | attached with…                          |
//! |-------------|---------------------------|-----------------------------------------|
//! | world       | world, or the scene root  | [`ChildOf`] — it inherits the transform  |
//! | interface   | interface                 | [`ChildOf`] — a UI tree inside a UI tree |
//! | interface   | world or the scene root   | nothing: it is mounted as a **UI root**  |
//! | world       | interface                 | refused                                  |
//!
//! The third row exists because that is what Bevy requires of a UI tree: its
//! root is a `Node` with no parent, and a `Node` under anything else is never
//! laid out. A scene should not have to know that, so the dispatcher lifts
//! such nodes to the top and records where they were written with
//! [`SceneParent`]. The fourth row is refused because an interface node has no
//! transform to place a child by, and a node silently drawn at the origin is
//! worse than an error.
//!
//! # Errors
//!
//! A node that is refused — by its plugin, or by the dispatcher before its
//! plugin sees it — does not abort the scene: the error is recorded, the node
//! and everything written under it are left out, and mounting continues with
//! the siblings. An author therefore sees every problem in one pass, and each
//! message says how much of the document it takes with it.

use std::collections::BTreeMap;

use bevy::ecs::prelude::{Bundle, ChildSpawner, Component, Entity, EntityWorldMut};
use bevy::ecs::world::World;
use bevy::math::{EulerRot, Quat, Vec3};
use bevy::transform::prelude::Transform;
use midori_scene::SceneNode;

use crate::error::MountError;
use crate::manifest::Space;
use crate::plugin::PluginRegistry;

fn bevy_transform(written: midori_scene::TransformSpec) -> Transform {
    Transform::from_xyz(written.x, written.y, written.z)
        .with_rotation(Quat::from_euler(
            EulerRot::XYZ,
            written.rotate[0],
            written.rotate[1],
            written.rotate[2],
        ))
        .with_scale(Vec3::from_array(written.scale))
}

/// Marks the entity a scene node was mounted as.
///
/// Every node of a mounted scene has exactly one such entity, so a node id —
/// the stable handle an author writes in the scene — always resolves to one
/// entity.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct SceneNodeRef {
    /// The node id from the scene document.
    pub id: String,
    /// The node kind from the scene document.
    pub kind: String,
    /// The id of the plugin that interpreted the node.
    pub plugin: String,
}

/// The entity of the node this node is written under in the scene document —
/// the scene root for a top-level node.
///
/// This is the *document's* hierarchy, for every node. It is not [`ChildOf`]:
/// an interface node lifted to a UI root keeps its [`SceneParent`] while
/// having no parent in Bevy's hierarchy (see the module docs).
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneParent {
    /// The entity of the node above, or of the scene root.
    pub entity: Entity,
}

/// The outcome of mounting a scene tree.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SceneMount {
    /// Everything that went wrong, in document order of the nodes concerned.
    pub issues: Vec<MountError>,
    /// The node id of every successfully mounted node and its entity.
    pub nodes: BTreeMap<String, Entity>,
}

impl SceneMount {
    /// Whether nothing went wrong.
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }
}

/// What a plugin is given to render one scene node.
///
/// The context borrows the node's own entity. A plugin adds components to it
/// with [`insert`](Self::insert), may spawn entities of its own under it with
/// [`with_children`](Self::with_children), and decides where the node's scene
/// children go:
///
/// - a plugin that never calls [`mount_children`](Self::mount_children) gets
///   the children mounted for it, as children of the node entity, once
///   its [`mount`](crate::ScenePlugin::mount) returns;
/// - a plugin that calls [`mount_children`](Self::mount_children) takes over:
///   whatever it mounted is all that gets mounted.
pub struct MountCtx<'a, 'w> {
    entity: &'a mut EntityWorldMut<'w>,
    registry: &'a PluginRegistry,
    mount: &'a mut SceneMount,
    space: Space,
    manual_children: bool,
}

impl<'a, 'w> MountCtx<'a, 'w> {
    /// The entity of the node being mounted.
    pub fn entity(&self) -> Entity {
        self.entity.id()
    }

    /// Reaches the world around the node: to read a resource, or to hand
    /// something to a system the plugin added.
    ///
    /// The entity cannot be touched while this runs — that is what the
    /// closure's scope buys — but everything else in the world can be.
    pub fn world_scope<U>(&mut self, func: impl FnOnce(&mut World) -> U) -> U {
        self.entity.world_scope(func)
    }

    /// The space the node lives in, as its kind declares.
    pub fn space(&self) -> Space {
        self.space
    }

    /// The registry of plugins, for a plugin that wants to look up siblings.
    pub fn registry(&self) -> &'a PluginRegistry {
        self.registry
    }

    /// Adds components to the node entity.
    pub fn insert(&mut self, bundle: impl Bundle) -> &mut Self {
        self.entity.insert(bundle);
        self
    }

    /// Spawns entities of the plugin's own under the node entity. They are
    /// inserted before any scene children, so children draw on top of them.
    pub fn with_children(&mut self, func: impl FnOnce(&mut ChildSpawner)) -> &mut Self {
        self.entity.with_children(func);
        self
    }

    /// Mounts scene nodes as children of the node entity, through the same
    /// dispatcher. Calling it takes over child mounting (see the type docs).
    pub fn mount_children(&mut self, children: &[SceneNode]) {
        let Self {
            entity,
            registry,
            mount,
            space,
            manual_children,
        } = self;
        entity.with_children(|spawner| {
            mount_all(spawner, children, registry, mount, Some(*space));
        });
        *manual_children = true;
    }

    /// Records a problem without refusing the node: the node stays mounted,
    /// with whatever the plugin managed to make of it.
    pub fn report(&mut self, error: MountError) {
        self.mount.issues.push(error);
    }
}

/// What a plugin says when asked to apply a changed configuration to a node
/// it has already mounted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refreshed {
    /// The node now shows the new configuration, on the entity it had.
    Applied,
    /// The plugin cannot change this where the node stands: the node, and
    /// everything under it, are mounted again.
    NeedsMount,
}

/// What a plugin is given to change a node it has already mounted.
///
/// The node keeps its entity, its transform and its children; what the plugin
/// put on the entity is its own to replace. This is called when a scene shown
/// while it is edited has a node whose `config` changed: the alternative is
/// taking the node out and mounting it again, which a window shows as a
/// flicker — and, for a node that loads something, as a gap while it loads
/// again. A plugin that cannot make its change here says so with
/// [`Refreshed::NeedsMount`] and nothing is lost but the steadiness.
pub struct RefreshCtx<'a, 'w> {
    entity: &'a mut EntityWorldMut<'w>,
}

impl<'a, 'w> RefreshCtx<'a, 'w> {
    /// A context to change the node mounted as `entity`.
    pub fn for_entity(entity: &'a mut EntityWorldMut<'w>) -> Self {
        Self { entity }
    }

    /// The entity of the node being changed.
    pub fn entity(&self) -> Entity {
        self.entity.id()
    }

    /// Reaches the world around the node: to read a resource, or to change
    /// something the plugin spawned under the node.
    pub fn world_scope<U>(&mut self, func: impl FnOnce(&mut World) -> U) -> U {
        self.entity.world_scope(func)
    }

    /// Adds components to the node entity, replacing any they have the same
    /// type as.
    pub fn insert(&mut self, bundle: impl Bundle) -> &mut Self {
        self.entity.insert(bundle);
        self
    }

    /// Takes components off the node entity.
    pub fn remove<B: Bundle>(&mut self) -> &mut Self {
        self.entity.remove::<B>();
        self
    }
}

/// Mounts one node where it belongs in a scene that is already mounted:
/// under `spawner`'s target, among siblings of the space `parent_space`
/// names (none, directly under the scene root).
pub fn mount_node(
    spawner: &mut ChildSpawner<'_>,
    node: &SceneNode,
    registry: &PluginRegistry,
    parent_space: Option<Space>,
) -> SceneMount {
    let mut mount = SceneMount::default();
    mount_one(spawner, node, registry, &mut mount, parent_space);
    mount
}

/// Mounts scene nodes as children of `spawner`'s target.
pub fn mount_nodes(
    spawner: &mut ChildSpawner<'_>,
    nodes: &[SceneNode],
    registry: &PluginRegistry,
) -> SceneMount {
    let mut mount = SceneMount::default();
    // Above a scene's top-level nodes there is no node, so no space.
    mount_all(spawner, nodes, registry, &mut mount, None);
    mount
}

fn mount_all(
    spawner: &mut ChildSpawner<'_>,
    nodes: &[SceneNode],
    registry: &PluginRegistry,
    mount: &mut SceneMount,
    parent_space: Option<Space>,
) {
    for node in nodes {
        mount_one(spawner, node, registry, mount, parent_space);
    }
}

/// How many nodes are written under `node`.
fn written_under(node: &SceneNode) -> usize {
    node.subtree().count().saturating_sub(1)
}

fn unowned(node: &SceneNode, registry: &PluginRegistry) -> MountError {
    MountError::UnknownKind {
        node_id: node.id.clone(),
        kind: node.kind.clone(),
        available: registry.available_kinds(),
        unmounted: written_under(node),
    }
}

/// A node that cannot be mounted leaves its whole subtree unreachable. The
/// node's own issue says how many nodes that takes with it; beyond that the
/// only things worth a message are the kinds in it that nobody owns, which the
/// author would otherwise fix one run at a time.
fn report_unreachable_subtree(node: &SceneNode, registry: &PluginRegistry, mount: &mut SceneMount) {
    for descendant in node.subtree().skip(1) {
        if registry.kind_owner(&descendant.kind).is_none() {
            mount.issues.push(unowned(descendant, registry));
        }
    }
}

/// Why the dispatcher itself refuses a node before its plugin sees it, if it
/// does. These are structural: they do not depend on the node's configuration.
fn structural_issue(
    node: &SceneNode,
    space: Space,
    parent_space: Option<Space>,
) -> Option<MountError> {
    if space == Space::Interface && node.transform.is_some() {
        return Some(MountError::config(
            node,
            "`transform` has no effect on interface nodes: layout positions them",
        ));
    }
    if space == Space::World && parent_space == Some(Space::Interface) {
        return Some(MountError::config(
            node,
            "a world-space node cannot be nested under an interface node: an interface node is \
             laid out on the window and has no transform to place a child by",
        ));
    }
    None
}

fn mount_one(
    spawner: &mut ChildSpawner<'_>,
    node: &SceneNode,
    registry: &PluginRegistry,
    mount: &mut SceneMount,
    parent_space: Option<Space>,
) {
    let Some(plugin) = registry.kind_owner(&node.kind) else {
        // Without this node there is nowhere to hang its subtree, so nothing
        // in it can be mounted.
        mount.issues.push(unowned(node, registry));
        report_unreachable_subtree(node, registry, mount);
        return;
    };
    let space = registry.space_of(&node.kind).unwrap_or_default();

    if let Some(issue) = structural_issue(node, space, parent_space) {
        mount
            .issues
            .push(issue.with_unmounted_under(written_under(node)));
        report_unreachable_subtree(node, registry, mount);
        return;
    }

    // Where the node was written, whoever ends up above it in Bevy's hierarchy.
    let scene_parent = spawner.target_entity();
    let reference = SceneNodeRef {
        id: node.id.clone(),
        kind: node.kind.clone(),
        plugin: plugin.manifest().id.clone(),
    };
    // An interface node joins its parent only when the parent is an interface
    // node too; otherwise it becomes a UI root, with no parent at all.
    let attached = match space {
        Space::World => true,
        Space::Interface => parent_space == Some(Space::Interface),
    };
    let mut entity = if attached {
        spawner.spawn(reference)
    } else {
        spawner.world_mut().spawn(reference)
    };
    entity.insert(SceneParent {
        entity: scene_parent,
    });
    // A **world** node always gets a `Transform`, declared or not.
    //
    // An entity without one is not "at the origin" in Bevy: it has no place in
    // the transform hierarchy at all, and propagation stops at it. Every entity
    // below then keeps a zero `GlobalTransform` and is drawn at the world
    // origin whatever the document, the plugin or the asset says — silently,
    // because a `Transform` on a *descendant* still reads back the value it was
    // given while the rendered result ignores it. Scenes that position their
    // nodes never see this; a scene that leaves `[nodes.transform]` out did.
    //
    // Interface nodes are different on purpose: Bevy's UI positions them with
    // `UiTransform`, which `Node` requires, so a `Transform` there is inert.
    // One is still inserted when the document declares it (that has always been
    // true and stays true), but its absence is not a hole.
    match (space, node.transform) {
        (Space::World, written) => {
            entity.insert(written.map_or_else(Transform::default, bevy_transform));
        }
        (Space::Interface, Some(transform)) => {
            entity.insert(bevy_transform(transform));
        }
        (Space::Interface, None) => {}
    }

    let outcome = {
        let mut ctx = MountCtx {
            entity: &mut entity,
            registry,
            mount,
            space,
            manual_children: false,
        };
        plugin.mount(node, &mut ctx).map(|()| ctx.manual_children)
    };

    match outcome {
        Ok(true) => {
            mount.nodes.insert(node.id.clone(), entity.id());
        }
        Ok(false) => {
            let id = entity.id();
            entity.with_children(|children| {
                mount_all(children, &node.children, registry, mount, Some(space));
            });
            mount.nodes.insert(node.id.clone(), id);
        }
        Err(error) => {
            // Whatever was written under the node goes with it; the message
            // says how much that is, the same way a refusal before mounting
            // does.
            mount
                .issues
                .push(error.with_unmounted_under(written_under(node)));
            // A plugin may have mounted some children before refusing; they go
            // with the node, and so must their index entries.
            for descendant in node.subtree() {
                mount.nodes.remove(&descendant.id);
            }
            entity.despawn();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use bevy::ecs::prelude::{ChildOf, ChildSpawner, Children, World};
    use midori_scene::SceneDocument;

    use super::*;
    use crate::plugin::PluginRegistry;
    use crate::plugin::test_support::{Behaviour, CARDS, FakePlugin, HUD, Probe, SHAPES};

    /// Two roots; the first has two children, the second of which carries a
    /// transform. Every kind in it lives in world space.
    const SCENE: &str = r#"
schema = 1
id = "t"

[[nodes]]
id = "stack"
kind = "card.stack"

  [[nodes.children]]
  id = "label"
  kind = "card.label"

  [[nodes.children]]
  id = "rect"
  kind = "glyph.rect"
  [nodes.children.transform]
  x = 3.0
  z = -0.5
  rotate = [0.3, 0.6, -0.2]
  scale = [2.0, 3.0, 4.0]

[[nodes]]
id = "solo"
kind = "glyph.rect"
"#;

    fn registry(cards: Behaviour, shapes: Option<Behaviour>) -> PluginRegistry {
        let mut registry = PluginRegistry::empty();
        let mut card_plugin = FakePlugin::new(CARDS, "cards");
        card_plugin.behaviour = cards;
        registry.register(card_plugin).unwrap();
        if let Some(shapes) = shapes {
            let mut shape_plugin = FakePlugin::new(SHAPES, "shapes");
            shape_plugin.behaviour = shapes;
            registry.register(shape_plugin).unwrap();
        }
        registry
    }

    fn with_hud(mut registry: PluginRegistry, behaviour: Behaviour) -> PluginRegistry {
        let mut hud = FakePlugin::new(HUD, "hud");
        hud.behaviour = behaviour;
        registry.register(hud).unwrap();
        registry
    }

    /// Mounts `scene` in a fresh world under a fresh scene root entity.
    fn mount(scene: &SceneDocument, registry: &PluginRegistry) -> (World, Entity, SceneMount) {
        let mut world = World::new();
        let root = world.spawn_empty().id();
        let mount = {
            let mut spawner = ChildSpawner::new(&mut world, root);
            mount_nodes(&mut spawner, &scene.nodes, registry)
        };
        (world, root, mount)
    }

    fn mount_text(text: &str, registry: &PluginRegistry) -> (World, Entity, SceneMount) {
        mount(&SceneDocument::parse(text).unwrap(), registry)
    }

    fn ids(mount: &SceneMount) -> Vec<String> {
        mount.nodes.keys().cloned().collect()
    }

    fn issue_nodes(mount: &SceneMount) -> Vec<String> {
        mount
            .issues
            .iter()
            .map(|issue| issue.node_id().to_owned())
            .collect()
    }

    /// The ids of a node's children in Bevy's hierarchy, in order; a
    /// plugin-owned child shows as `<plugin-owned>`.
    fn children_of<'a>(world: &World, mount: &'a SceneMount, id: &str) -> Vec<&'a str> {
        let by_entity: BTreeMap<Entity, &'a str> = mount
            .nodes
            .iter()
            .map(|(id, entity)| (*entity, id.as_str()))
            .collect();
        world
            .entity(mount.nodes[id])
            .get::<Children>()
            .map(|children| {
                children
                    .iter()
                    .map(|child| by_entity.get(child).copied().unwrap_or("<plugin-owned>"))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn parent_in_bevy(world: &World, mount: &SceneMount, id: &str) -> Option<Entity> {
        world
            .entity(mount.nodes[id])
            .get::<ChildOf>()
            .map(ChildOf::parent)
    }

    fn scene_parent(world: &World, mount: &SceneMount, id: &str) -> Entity {
        world
            .entity(mount.nodes[id])
            .get::<SceneParent>()
            .unwrap()
            .entity
    }

    #[test]
    fn mounts_every_node_through_the_plugin_that_owns_its_kind() {
        let scene = SceneDocument::parse(SCENE).unwrap();
        let (world, root, mount) =
            mount(&scene, &registry(Behaviour::Plain, Some(Behaviour::Plain)));

        assert!(mount.is_clean(), "{:?}", mount.issues);
        assert_eq!(ids(&mount), ["label", "rect", "solo", "stack"]);

        for (id, kind, plugin, marker) in [
            ("stack", "card.stack", "cards", "cards"),
            ("label", "card.label", "cards", "cards"),
            ("rect", "glyph.rect", "shapes", "shapes"),
            ("solo", "glyph.rect", "shapes", "shapes"),
        ] {
            let entity = mount.nodes[id];
            let reference = world.entity(entity).get::<SceneNodeRef>().unwrap();
            assert_eq!(
                (
                    reference.id.as_str(),
                    reference.kind.as_str(),
                    reference.plugin.as_str()
                ),
                (id, kind, plugin)
            );
            assert_eq!(world.entity(entity).get::<Probe>().unwrap().0, marker);
        }

        // World nodes mirror the document in Bevy's hierarchy, and the
        // document's hierarchy is recorded for each of them.
        assert_eq!(children_of(&world, &mount, "stack"), ["label", "rect"]);
        let root_children: Vec<Entity> = world
            .entity(root)
            .get::<Children>()
            .map(|children| children.iter().copied().collect())
            .unwrap_or_default();
        assert_eq!(root_children, [mount.nodes["stack"], mount.nodes["solo"]]);
        for (id, above) in [
            ("stack", root),
            ("solo", root),
            ("label", mount.nodes["stack"]),
            ("rect", mount.nodes["stack"]),
        ] {
            assert_eq!(parent_in_bevy(&world, &mount, id), Some(above), "{id}");
            assert_eq!(scene_parent(&world, &mount, id), above, "{id}");
        }

        // A declared transform reaches the node entity.
        let rect = world
            .entity(mount.nodes["rect"])
            .get::<Transform>()
            .unwrap();
        assert_eq!(rect.translation.x, 3.0);
        assert_eq!(rect.translation.z, -0.5);
        let (rx, ry, rz) = rect.rotation.to_euler(EulerRot::XYZ);
        assert!((rx - 0.3).abs() < 1e-6, "x rotation: {rx}");
        assert!((ry - 0.6).abs() < 1e-6, "y rotation: {ry}");
        assert!((rz + 0.2).abs() < 1e-6, "z rotation: {rz}");
        assert_eq!(rect.scale, Vec3::new(2.0, 3.0, 4.0));
        // An undeclared one still reaches it: the identity. A world node
        // without a `Transform` is not "at the origin" — it is outside the
        // transform hierarchy, and everything under it is drawn at the origin
        // no matter what it says. Which is why this asserts the component's
        // presence and not its absence.
        let stack = world
            .entity(mount.nodes["stack"])
            .get::<Transform>()
            .unwrap();
        assert_eq!(*stack, Transform::default(), "unpositioned is the identity");
    }

    #[test]
    fn an_unknown_kind_is_reported_with_what_is_available() {
        let scene = SceneDocument::parse(SCENE).unwrap();
        let (world, _root, mount) = mount(&scene, &registry(Behaviour::Plain, None));

        assert_eq!(issue_nodes(&mount), ["rect", "solo"]);
        assert_eq!(
            mount.issues[0].to_string(),
            "no plugin provides kind `glyph.rect` (available: card.label, card.stack)"
        );
        assert_eq!(ids(&mount), ["label", "stack"]);
        assert_eq!(children_of(&world, &mount, "stack"), ["label"]);
    }

    #[test]
    fn unknown_kinds_inside_an_unreachable_subtree_are_all_reported() {
        let (world, root, mount) = mount_text(
            r#"
schema = 1
id = "t"
[[nodes]]
id = "ghost"
kind = "ghost.missing"
  [[nodes.children]]
  id = "a"
  kind = "nope.nope"
  [[nodes.children]]
  id = "b"
  kind = "card.label"
"#,
            &registry(Behaviour::Plain, None),
        );
        let _ = (world, root);

        // `ghost` and `a` name kinds nobody owns; `b` names an owned kind that
        // simply cannot be reached, which is not worth a message of its own —
        // but not a silent loss either: each refusal says what went with it.
        assert_eq!(issue_nodes(&mount), ["ghost", "a"]);
        assert!(mount.nodes.is_empty());
        let [ghost, a] = &mount.issues[..] else {
            panic!("expected exactly two issues");
        };
        assert_eq!(
            ghost.to_string(),
            "no plugin provides kind `ghost.missing` (available: card.label, card.stack); \
             2 node(s) under it were not mounted"
        );
        assert_eq!(
            a.to_string(),
            "no plugin provides kind `nope.nope` (available: card.label, card.stack)"
        );
    }

    #[test]
    fn a_refused_node_is_dropped_with_its_subtree() {
        let scene = SceneDocument::parse(SCENE).unwrap();
        let (world, _root, mount) =
            mount(&scene, &registry(Behaviour::Plain, Some(Behaviour::Refuse)));

        assert_eq!(issue_nodes(&mount), ["rect", "solo"]);
        assert!(
            mount
                .issues
                .iter()
                .all(|issue| issue.to_string() == "refused by test")
        );
        assert_eq!(ids(&mount), ["label", "stack"]);
        assert_eq!(children_of(&world, &mount, "stack"), ["label"]);
    }

    #[test]
    fn refusing_after_mounting_children_drops_them_too() {
        let scene = SceneDocument::parse(SCENE).unwrap();
        let (world, root, mount) = mount(
            &scene,
            &registry(Behaviour::MountThenRefuse, Some(Behaviour::Plain)),
        );

        // The behaviour applies to every kind the plugin owns, so `label`
        // refuses on its own account, inside `stack`'s mount, before `stack`
        // itself does. `rect` was never reached and never reports.
        assert_eq!(issue_nodes(&mount), ["label", "stack"]);
        assert_eq!(ids(&mount), ["solo"]);
        // `label` had nothing under it. `stack` had `label` and `rect`
        // written under it, so its message says two nodes went with it.
        let messages: Vec<String> = mount.issues.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            [
                "refused after mounting",
                "refused after mounting; 2 node(s) under it were not mounted",
            ]
        );
        // `stack`, `label` and `rect` are gone; only `solo` hangs off the root.
        let remaining: Vec<Entity> = world
            .entity(root)
            .get::<Children>()
            .map(|children| children.iter().copied().collect())
            .unwrap_or_default();
        assert_eq!(remaining, [mount.nodes["solo"]]);
    }

    #[test]
    fn a_plugin_can_take_over_child_mounting() {
        let scene = SceneDocument::parse(SCENE).unwrap();
        let (world, _root, mount) = mount(
            &scene,
            &registry(Behaviour::ManualSubset, Some(Behaviour::Plain)),
        );

        assert!(mount.is_clean());
        // The plugin mounted only the first child; the dispatcher added nothing.
        assert_eq!(ids(&mount), ["label", "solo", "stack"]);
        assert_eq!(children_of(&world, &mount, "stack"), ["label"]);
    }

    #[test]
    fn a_reported_issue_keeps_the_node() {
        let scene = SceneDocument::parse(SCENE).unwrap();
        let (world, root, mount) = mount(
            &scene,
            &registry(Behaviour::ReportAndContinue, Some(Behaviour::Plain)),
        );

        // Both card kinds report, in document order, and both stay mounted.
        assert_eq!(issue_nodes(&mount), ["stack", "label"]);
        assert_eq!(mount.issues[0].kind(), "card.stack");
        assert_eq!(mount.issues[0].to_string(), "reported but mounted");
        assert_eq!(ids(&mount), ["label", "rect", "solo", "stack"]);
        assert!(!mount.is_clean());
        assert_eq!(children_of(&world, &mount, "stack"), ["label", "rect"]);
        let _ = root;
    }

    #[test]
    fn plugin_owned_children_come_before_scene_children() {
        let scene = SceneDocument::parse(SCENE).unwrap();
        let (world, _root, mount) = mount(
            &scene,
            &registry(Behaviour::OwnChild, Some(Behaviour::Plain)),
        );

        assert!(mount.is_clean());
        assert_eq!(
            children_of(&world, &mount, "stack"),
            ["<plugin-owned>", "label", "rect"]
        );
        assert_eq!(children_of(&world, &mount, "label"), ["<plugin-owned>"]);
        // A plugin-owned entity is not a scene node and has no node reference.
        assert_eq!(ids(&mount), ["label", "rect", "solo", "stack"]);
    }

    #[test]
    fn mounting_an_empty_list_mounts_nothing() {
        let scene = SceneDocument::parse(SCENE).unwrap();
        let registry = registry(Behaviour::Plain, Some(Behaviour::Plain));
        let (mut world, root, _) = mount(&scene, &registry);

        let before = world.entities().len();
        let empty = {
            let mut spawner = ChildSpawner::new(&mut world, root);
            mount_nodes(&mut spawner, &[], &registry)
        };
        assert!(empty.is_clean());
        assert!(empty.nodes.is_empty());
        assert_eq!(world.entities().len(), before);
    }

    // ---- where a node hangs: the space rules -----------------------------

    #[test]
    fn an_interface_node_with_no_interface_parent_is_mounted_as_a_ui_root() {
        let registry = with_hud(registry(Behaviour::Plain, None), Behaviour::Plain);
        let (world, root, mount) = mount_text(
            r#"
schema = 1
id = "t"
[[nodes]]
id = "frame"
kind = "hud.frame"
"#,
            &registry,
        );
        assert!(mount.is_clean(), "{:?}", mount.issues);

        // A UI root has no parent in Bevy's hierarchy: that is what makes
        // Bevy lay it out. The document still says where it was written.
        assert_eq!(parent_in_bevy(&world, &mount, "frame"), None);
        assert_eq!(scene_parent(&world, &mount, "frame"), root);
        assert!(world.entity(root).get::<Children>().is_none());
    }

    #[test]
    fn an_interface_node_under_an_interface_node_joins_its_tree() {
        let registry = with_hud(registry(Behaviour::Plain, None), Behaviour::Plain);
        let (world, _root, mount) = mount_text(
            r#"
schema = 1
id = "t"
[[nodes]]
id = "frame"
kind = "hud.frame"
  [[nodes.children]]
  id = "speed"
  kind = "hud.readout"
  [[nodes.children]]
  id = "heading"
  kind = "hud.readout"
"#,
            &registry,
        );
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let frame = mount.nodes["frame"];
        assert_eq!(parent_in_bevy(&world, &mount, "speed"), Some(frame));
        assert_eq!(parent_in_bevy(&world, &mount, "heading"), Some(frame));
        assert_eq!(children_of(&world, &mount, "frame"), ["speed", "heading"]);
        // Interface nodes carry no transform, declared or not.
        for id in ["frame", "speed", "heading"] {
            assert!(
                world.entity(mount.nodes[id]).get::<Transform>().is_none(),
                "{id}"
            );
        }
    }

    #[test]
    fn an_interface_node_under_a_world_node_is_lifted_to_the_top() {
        let registry = with_hud(
            registry(Behaviour::Plain, Some(Behaviour::Plain)),
            Behaviour::Plain,
        );
        let (world, root, mount) = mount_text(
            r#"
schema = 1
id = "t"
[[nodes]]
id = "stack"
kind = "card.stack"
  [[nodes.children]]
  id = "rect"
  kind = "glyph.rect"
    [[nodes.children.children]]
    id = "tag"
    kind = "hud.readout"
"#,
            &registry,
        );
        assert!(mount.is_clean(), "{:?}", mount.issues);
        // `rect` is a world node: it hangs below `stack` as always…
        assert_eq!(
            parent_in_bevy(&world, &mount, "rect"),
            Some(mount.nodes["stack"])
        );
        // …while `tag`, written under it, is a UI root.
        assert_eq!(parent_in_bevy(&world, &mount, "tag"), None);
        assert_eq!(scene_parent(&world, &mount, "tag"), mount.nodes["rect"]);
        assert!(children_of(&world, &mount, "rect").is_empty());
        // The scene root only ever has the nodes attached to it.
        let attached = world
            .entity(root)
            .get::<Children>()
            .map_or(0, |children| children.len());
        assert_eq!(attached, 1);
    }

    #[test]
    fn a_world_node_under_an_interface_node_is_refused() {
        let registry = with_hud(
            registry(Behaviour::Plain, Some(Behaviour::Plain)),
            Behaviour::Plain,
        );
        let (world, root, mount) = mount_text(
            r#"
schema = 1
id = "t"
[[nodes]]
id = "frame"
kind = "hud.frame"
  [[nodes.children]]
  id = "lost"
  kind = "glyph.rect"
    [[nodes.children.children]]
    id = "deeper"
    kind = "hud.readout"
"#,
            &registry,
        );
        assert_eq!(issue_nodes(&mount), ["lost"]);
        assert_eq!(
            mount.issues[0].to_string(),
            "a world-space node cannot be nested under an interface node: an interface node is \
             laid out on the window and has no transform to place a child by; \
             1 node(s) under it were not mounted"
        );
        // `frame` is up; `lost` and everything under it is not.
        assert_eq!(ids(&mount), ["frame"]);
        assert!(world.entity(root).get::<Children>().is_none());
    }

    #[test]
    fn an_interface_node_refuses_a_transform_whatever_it_is_nested_in() {
        let registry = with_hud(registry(Behaviour::Plain, None), Behaviour::Plain);
        let (_world, _root, mount) = mount_text(
            r#"
schema = 1
id = "t"
[[nodes]]
id = "frame"
kind = "hud.frame"
[nodes.transform]
x = 4.0
  [[nodes.children]]
  id = "speed"
  kind = "hud.readout"
  [nodes.children.transform]
  y = 2.0
"#,
            &registry,
        );
        // `frame` is refused before its plugin sees it; so is everything
        // under it, and the message says so. `speed` itself is never reached,
        // so its own transform is not what is reported.
        assert_eq!(issue_nodes(&mount), ["frame"]);
        assert_eq!(
            mount.issues[0].to_string(),
            "`transform` has no effect on interface nodes: layout positions them; \
             1 node(s) under it were not mounted"
        );
        assert!(mount.nodes.is_empty());
    }

    #[test]
    fn the_plugin_is_told_which_space_its_node_lives_in() {
        // Both plugins announce the space they are told, so one scene shows
        // the two answers side by side.
        let registry = with_hud(
            registry(Behaviour::Plain, Some(Behaviour::AnnounceSpace)),
            Behaviour::AnnounceSpace,
        );
        let (world, _root, mount) = mount_text(
            r#"
schema = 1
id = "t"
[[nodes]]
id = "frame"
kind = "hud.frame"
  [[nodes.children]]
  id = "speed"
  kind = "hud.readout"
[[nodes]]
id = "rect"
kind = "glyph.rect"
"#,
            &registry,
        );
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let announced = |id: &str| {
            world
                .entity(mount.nodes[id])
                .get::<Probe>()
                .map(|probe| probe.0)
        };
        assert_eq!(announced("frame"), Some("space:interface"));
        assert_eq!(announced("speed"), Some("space:interface"));
        assert_eq!(announced("rect"), Some("space:world"));
    }
}
