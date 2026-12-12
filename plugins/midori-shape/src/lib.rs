//! Official plugin: world-space filled shapes, rendered as Bevy sprites.
//!
//! The plugin owns the scene node kind `shape.rect`, declared in its
//! `akivili.plugin.toml` and interpreted straight from the scene document:
//!
//! ```toml
//! [[nodes]]
//! id = "plate"
//! kind = "shape.rect"
//! [nodes.transform]
//! x = -120.0
//! y = 40.0
//! [nodes.config]
//! size = [320.0, 180.0]
//! color = "#334155"
//! anchor = "top-left"
//! ```
//!
//! Unlike the interface kinds, a shape lives in world space: the engine places
//! it by the node's `[transform]`, and the plugin draws it around the anchor.

#![forbid(unsafe_code)]

use bevy::math::Vec2;
use bevy::sprite::{Anchor, Sprite};
use midori_plugin::values::ColorSpec;
use midori_plugin::{
    MountCtx, MountError, PluginManifest, RefreshCtx, Refreshed, SceneNode, ScenePlugin,
    bundled_manifest, parse_config,
};
use serde::Deserialize;

/// The manifest compiled into the plugin.
pub const MANIFEST: &str = include_str!("../akivili.plugin.toml");

/// Which point of the shape sits on the node's transform.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AnchorName {
    /// The middle of the shape.
    #[default]
    Center,
    /// The top-left corner.
    TopLeft,
    /// The top-right corner.
    TopRight,
    /// The bottom-left corner.
    BottomLeft,
    /// The bottom-right corner.
    BottomRight,
}

impl AnchorName {
    /// The Bevy anchor with the same meaning.
    pub fn anchor(self) -> Anchor {
        match self {
            Self::Center => Anchor::CENTER,
            Self::TopLeft => Anchor::TOP_LEFT,
            Self::TopRight => Anchor::TOP_RIGHT,
            Self::BottomLeft => Anchor::BOTTOM_LEFT,
            Self::BottomRight => Anchor::BOTTOM_RIGHT,
        }
    }
}

/// The configuration of a `shape.rect`. `size` is the only required key.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RectConfig {
    /// The width and height in world units: `[width, height]`.
    pub size: [f32; 2],
    /// The fill color.
    #[serde(default)]
    pub color: ColorSpec,
    /// Which point of the shape sits on the node's transform.
    #[serde(default)]
    pub anchor: AnchorName,
}

impl RectConfig {
    /// The sprite this configuration draws, with the point of it that sits on
    /// the node's transform.
    fn parts(self, node: &SceneNode) -> Result<(Sprite, Anchor), MountError> {
        let [width, height] = self.size;
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
            return Err(MountError::config(
                node,
                "`size` must be two positive numbers, `[width, height]`",
            ));
        }
        Ok((
            Sprite {
                color: self.color.into(),
                custom_size: Some(Vec2::new(width, height)),
                ..Default::default()
            },
            self.anchor.anchor(),
        ))
    }

    /// Mounts the node: adds the sprite to the node entity.
    pub fn mount(self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        let (sprite, anchor) = self.parts(node)?;
        ctx.insert((sprite, anchor));
        Ok(())
    }

    /// A rectangle is one sprite on the node: changing it in place is the
    /// same insert as mounting it.
    pub fn refresh(
        self,
        node: &SceneNode,
        ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        let (sprite, anchor) = self.parts(node)?;
        ctx.insert((sprite, anchor));
        Ok(Refreshed::Applied)
    }
}

/// The shape plugin: `shape.rect`.
pub struct ShapePlugin {
    manifest: PluginManifest,
}

impl Default for ShapePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl ShapePlugin {
    /// The plugin, with its compiled-in manifest.
    pub fn new() -> Self {
        Self {
            manifest: bundled_manifest(MANIFEST),
        }
    }
}

impl ScenePlugin for ShapePlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        match node.kind.as_str() {
            "shape.rect" => parse_config::<RectConfig>(node)?.mount(node, ctx),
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
            "shape.rect" => parse_config::<RectConfig>(now)?.refresh(now, ctx),
            other => Err(MountError::config(
                now,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use bevy::color::Srgba;
    use bevy::ecs::prelude::{ChildSpawner, World};
    use bevy::transform::prelude::Transform;
    use midori_plugin::{PluginRegistry, SceneDocument, SceneMount, mount_nodes};

    use super::*;

    fn mount_text(text: &str) -> (World, SceneMount) {
        let scene = SceneDocument::parse(text).unwrap();
        let mut registry = PluginRegistry::empty();
        registry.register(ShapePlugin::new()).unwrap();
        let mut world = World::new();
        let root = world.spawn_empty().id();
        let mount = {
            let mut spawner = ChildSpawner::new(&mut world, root);
            mount_nodes(&mut spawner, &scene.nodes, &registry)
        };
        (world, mount)
    }

    fn one_node(config: &str) -> String {
        format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"shape.rect\"\n[nodes.config]\n{config}"
        )
    }

    /// The one-node scene with extra envelope tables (such as a transform)
    /// placed before the `config` table.
    fn one_node_with(envelope: &str, config: &str) -> String {
        format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"shape.rect\"\n{envelope}[nodes.config]\n{config}"
        )
    }

    fn mounted(world: &World, mount: &SceneMount) -> bevy::ecs::entity::Entity {
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let entity = mount.nodes["n"];
        assert!(world.get_entity(entity).is_ok());
        entity
    }

    #[test]
    fn the_compiled_in_manifest_is_valid_and_matches_the_code() {
        let plugin = ShapePlugin::new();
        let kinds: Vec<&str> = plugin
            .manifest()
            .kinds()
            .iter()
            .map(|k| k.kind.as_str())
            .collect();
        assert_eq!(kinds, ["shape.rect"]);
        assert_eq!(plugin.manifest().id, "midori-shape");
        assert_eq!(plugin.title("en"), "Shapes");
    }

    #[test]
    fn a_rect_becomes_a_sized_sprite() {
        let (world, mount) = mount_text(&one_node_with(
            "[nodes.transform]\nx = -120.0\ny = 40.0\n",
            "size = [320.0, 180.0]\ncolor = \"#334155\"\nanchor = \"top-left\"\n",
        ));
        let reference = world.entity(mounted(&world, &mount));
        let sprite = reference.get::<Sprite>().unwrap();
        assert_eq!(sprite.custom_size, Some(Vec2::new(320.0, 180.0)));
        assert_eq!(sprite.color, Srgba::hex("#334155").unwrap().into());
        assert_eq!(*reference.get::<Anchor>().unwrap(), Anchor::TOP_LEFT);
        // The node's transform reached the entity, placed by the dispatcher.
        let transform = reference.get::<Transform>().unwrap();
        assert_eq!(transform.translation.x, -120.0);
        assert_eq!(transform.translation.y, 40.0);
    }

    #[test]
    fn a_rect_defaults_to_a_white_centered_sprite_at_the_origin() {
        let (world, mount) = mount_text(&one_node("size = [10.0, 20.0]\n"));
        let reference = world.entity(mounted(&world, &mount));
        let sprite = reference.get::<Sprite>().unwrap();
        assert_eq!(sprite.color, ColorSpec::WHITE.color());
        assert_eq!(sprite.custom_size, Some(Vec2::new(10.0, 20.0)));
        assert_eq!(*reference.get::<Anchor>().unwrap(), Anchor::CENTER);
        // No transform was declared, so the dispatcher added none; the
        // sprite's own required default places it at the origin.
        assert_eq!(
            reference.get::<Transform>().unwrap().translation,
            Vec2::ZERO.extend(0.0)
        );
    }

    #[test]
    fn size_is_required_and_range_checked() {
        let (_, mount) = mount_text(&one_node(""));
        assert!(mount.issues[0].to_string().contains("missing field `size`"));

        for size in [
            "[0.0, 10.0]",
            "[-1.0, 10.0]",
            "[10.0]",
            "[10.0, 20.0, 30.0]",
        ] {
            let (_, mount) = mount_text(&one_node(&format!("size = {size}\n")));
            assert!(!mount.is_clean(), "size = {size} must be refused");
            assert!(mount.nodes.is_empty(), "size = {size} must not mount");
        }
        let (_, mount) = mount_text(&one_node("size = [1.0, 10.0]\n"));
        assert!(mount.is_clean(), "{:?}", mount.issues);
    }

    #[test]
    fn a_mistyped_key_is_named() {
        let (_, mount) = mount_text(&one_node("size = [1.0, 1.0]\ncolour = \"#ffffff\"\n"));
        let message = mount.issues[0].to_string();
        assert!(
            message.starts_with("invalid config: unknown field `colour`"),
            "{message}"
        );
        assert!(message.contains("`color`"), "{message}");
    }
    // ---- changing a rect where it stands ----------------------------------

    fn rect(config: &str) -> SceneDocument {
        SceneDocument::parse(&one_node(config)).unwrap()
    }

    #[test]
    fn a_rect_is_repainted_and_resized_where_it_stands() {
        let was = rect("size = [2.0, 1.0]\ncolor = \"#ff0000\"\nanchor = \"top-left\"\n");
        let (mut world, mount) = mount_text(&one_node(
            "size = [2.0, 1.0]\ncolor = \"#ff0000\"\nanchor = \"top-left\"\n",
        ));
        let entity = mounted(&world, &mount);
        let now = rect("size = [4.0, 3.0]\ncolor = \"#00ff00\"\n");

        let answer = ShapePlugin::new()
            .refresh(
                &was.nodes[0],
                &now.nodes[0],
                &mut RefreshCtx::for_entity(&mut world.get_entity_mut(entity).unwrap()),
            )
            .unwrap();

        assert_eq!(answer, Refreshed::Applied);
        let sprite = world.entity(entity).get::<Sprite>().unwrap();
        assert_eq!(sprite.color, Srgba::hex("#00ff00").unwrap().into());
        assert_eq!(sprite.custom_size, Some(Vec2::new(4.0, 3.0)));
        // The anchor not written is the default one.
        assert_eq!(
            *world.entity(entity).get::<Anchor>().unwrap(),
            Anchor::CENTER
        );
    }

    #[test]
    fn a_rect_that_cannot_be_shown_is_refused_by_the_refresh_and_left_as_it_was() {
        let was = rect("size = [2.0, 1.0]\ncolor = \"#ff0000\"\n");
        let (mut world, mount) = mount_text(&one_node("size = [2.0, 1.0]\ncolor = \"#ff0000\"\n"));
        let entity = mounted(&world, &mount);
        let now = rect("size = [0.0, 1.0]\ncolor = \"#00ff00\"\n");

        let refused = ShapePlugin::new().refresh(
            &was.nodes[0],
            &now.nodes[0],
            &mut RefreshCtx::for_entity(&mut world.get_entity_mut(entity).unwrap()),
        );

        let error = refused.unwrap_err();
        assert!(error.to_string().contains("size"), "{error}");
        assert_eq!(error.node_id(), "n");
        // Nothing half-applied: the sprite is the one it had.
        assert_eq!(
            world.entity(entity).get::<Sprite>().unwrap().color,
            Srgba::hex("#ff0000").unwrap().into()
        );
    }
}
