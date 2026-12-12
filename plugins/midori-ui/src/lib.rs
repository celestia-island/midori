//! Official plugin: interface nodes and text, laid out by Bevy UI.
//!
//! The plugin owns two scene node kinds, declared in its
//! `akivili.plugin.toml`:
//!
//! - `ui.node` — a flexbox container ([`NodeConfig`](node::NodeConfig));
//! - `ui.text` — a single run of text ([`TextConfig`](text::TextConfig)).
//!
//! Both are interpreted straight from the scene document. A scene author
//! writes a node, gives it one of these kinds and a `[config]` table, and the
//! plugin turns that table into Bevy UI components; the engine never hears
//! about padding or font sizes.
//!
//! ```toml
//! [[nodes]]
//! id = "panel"
//! kind = "ui.node"
//! [nodes.config]
//! direction = "column"
//! padding = 16
//! background = "#1f2937"
//!
//!   [[nodes.children]]
//!   id = "title"
//!   kind = "ui.text"
//!   [nodes.children.config]
//!   text = "Hello"
//!   size = 32
//! ```
//!
//! Both kinds live in the interface space (`space = "interface"` in the
//! manifest). That is what makes the dispatcher mount a top-level `ui.node` as
//! a UI root and refuse a `[transform]` on either kind: interface nodes are
//! positioned by layout.

#![forbid(unsafe_code)]

pub mod geometry;
pub mod node;
pub mod text;

use midori_plugin::{
    MountCtx, MountError, PluginManifest, RefreshCtx, Refreshed, SceneNode, ScenePlugin, Space,
    bundled_manifest, parse_config,
};

/// The manifest compiled into the plugin.
pub const MANIFEST: &str = include_str!("../akivili.plugin.toml");

/// The interface plugin: `ui.node` and `ui.text`.
pub struct UiPlugin {
    manifest: PluginManifest,
}

impl Default for UiPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl UiPlugin {
    /// The plugin, with its compiled-in manifest.
    pub fn new() -> Self {
        Self {
            manifest: bundled_manifest(MANIFEST),
        }
    }
}

impl ScenePlugin for UiPlugin {
    /// The font file a text node names, so a pack can carry it.
    fn files(&self, node: &SceneNode) -> Vec<(String, String)> {
        if node.kind != "ui.text" {
            return Vec::new();
        }
        match midori_plugin::parse_config::<crate::text::TextConfig>(node) {
            Ok(config) => config
                .font_file
                .into_iter()
                .map(|font| ("font_file".to_owned(), font))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        debug_assert_eq!(ctx.space(), Space::Interface, "the manifest says so");
        match node.kind.as_str() {
            "ui.node" => parse_config::<node::NodeConfig>(node)?.mount(node, ctx),
            "ui.text" => parse_config::<text::TextConfig>(node)?.mount(node, ctx),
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
            "ui.node" => parse_config::<node::NodeConfig>(now)?.refresh(now, ctx),
            "ui.text" => parse_config::<text::TextConfig>(now)?.refresh(now, ctx),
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

    use bevy::color::{Color, Srgba};
    use bevy::ecs::entity::Entity;
    use bevy::ecs::prelude::{ChildOf, ChildSpawner, World};
    use bevy::text::{FontSize, FontStyle, FontWeight, TextColor, TextFont, TextLayout};
    use bevy::ui::prelude::{
        AlignItems, BackgroundColor, BorderColor, BorderRadius, Display, FlexDirection,
        JustifyContent, Node, Text, UiRect, Val,
    };
    use midori_plugin::{
        ColorSpec, PluginRegistry, SceneDocument, SceneMount, SceneNodeRef, mount_nodes,
    };

    use super::*;

    /// Mounts scene text in a world that knows where the scene's files are.
    fn mount_text_with_assets(text: &str, root: &std::path::Path) -> (World, SceneMount) {
        let scene = SceneDocument::parse(text).unwrap();
        let registry = registry();
        let mut world = World::new();
        world.insert_resource(midori_plugin::SceneAssets::new(root));
        let root_entity = world.spawn_empty().id();
        let mount = {
            let mut spawner = ChildSpawner::new(&mut world, root_entity);
            mount_nodes(&mut spawner, &scene.nodes, &registry)
        };
        (world, mount)
    }

    fn registry() -> PluginRegistry {
        let mut registry = PluginRegistry::empty();
        registry.register(UiPlugin::new()).unwrap();
        registry
    }

    /// A one-node scene with the given kind and `config` table text (the body
    /// of `[nodes.config]`, or empty for no config at all).
    fn one_node(kind: &str, config: &str) -> String {
        let mut text =
            format!("schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"{kind}\"\n");
        if !config.is_empty() {
            text.push_str("[nodes.config]\n");
            text.push_str(config);
        }
        text
    }

    /// Mounts scene text in a fresh world.
    fn mount_text(text: &str) -> (World, SceneMount) {
        let scene = SceneDocument::parse(text).unwrap();
        let registry = registry();
        let mut world = World::new();
        let root = world.spawn_empty().id();
        let mount = {
            let mut spawner = ChildSpawner::new(&mut world, root);
            mount_nodes(&mut spawner, &scene.nodes, &registry)
        };
        (world, mount)
    }

    /// The entity of the single node `n`, which must have mounted cleanly.
    fn mounted(world: &World, mount: &SceneMount) -> Entity {
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let entity = mount.nodes["n"];
        assert!(world.get_entity(entity).is_ok());
        entity
    }

    fn hex(text: &str) -> Color {
        Srgba::hex(text).unwrap().into()
    }

    #[test]
    fn the_compiled_in_manifest_is_valid_and_matches_the_code() {
        let plugin = UiPlugin::new();
        let kinds: Vec<&str> = plugin
            .manifest()
            .kinds()
            .iter()
            .map(|k| k.kind.as_str())
            .collect();
        assert_eq!(kinds, ["ui.node", "ui.text"]);
        assert_eq!(plugin.manifest().id, "midori-ui");
        assert_eq!(plugin.title("zh-Hans"), "界面");
        assert_eq!(
            plugin.title("pt"),
            "Interface nodes and text, laid out by Bevy UI."
        );
        assert_eq!(UiPlugin::default().manifest(), plugin.manifest());
    }

    #[test]
    fn every_declared_kind_mounts() {
        for kind in ["ui.node", "ui.text"] {
            let (world, mount) = mount_text(&one_node(
                kind,
                if kind == "ui.text" {
                    "text = \"x\"\n"
                } else {
                    ""
                },
            ));
            mounted(&world, &mount);
        }
    }

    #[test]
    fn a_container_becomes_a_ui_node() {
        let (world, mount) = mount_text(&one_node(
            "ui.node",
            "direction = \"column\"\nwidth = 640\nheight = \"50%\"\npadding = [16, 24]\ngap = 12\njustify = \"space_between\"\nalign = \"center\"\nwrap = true\ngrow = 1\nbackground = \"#1f2937\"\n",
        ));
        let node = world.entity(mounted(&world, &mount)).get::<Node>().unwrap();
        assert_eq!(node.flex_direction, FlexDirection::Column);
        assert_eq!(node.width, Val::Px(640.0));
        assert_eq!(node.height, Val::Percent(50.0));
        assert_eq!(node.padding, UiRect::px(24.0, 24.0, 16.0, 16.0));
        assert_eq!(node.row_gap, Val::Px(12.0));
        assert_eq!(node.column_gap, Val::Px(12.0));
        assert_eq!(node.justify_content, JustifyContent::SpaceBetween);
        assert_eq!(node.align_items, AlignItems::Center);
        assert_eq!(node.flex_wrap, bevy::ui::prelude::FlexWrap::Wrap);
        assert_eq!(node.flex_grow, 1.0);
        let background = world
            .entity(mounted(&world, &mount))
            .get::<BackgroundColor>()
            .unwrap();
        assert_eq!(background.0, hex("#1f2937"));
    }

    #[test]
    fn a_container_defaults_to_a_plain_flexbox() {
        let (world, mount) = mount_text(&one_node("ui.node", ""));
        let entity = mounted(&world, &mount);
        let node = world.entity(entity).get::<Node>().unwrap();
        assert_eq!(node.display, Display::Flex);
        assert_eq!(node.flex_direction, FlexDirection::Row);
        assert_eq!(node.width, Val::Auto);
        assert_eq!(node.height, Val::Auto);
        assert_eq!(node.padding, UiRect::DEFAULT);
        assert_eq!(node.row_gap, Val::Px(0.0));
        // A `Node` requires both colors, so Bevy fills in its transparent
        // defaults when the scene asks for none.
        assert_eq!(
            world.entity(entity).get::<BackgroundColor>().unwrap(),
            &BackgroundColor::DEFAULT
        );
        assert_eq!(
            world.entity(entity).get::<BorderColor>().unwrap(),
            &BorderColor::DEFAULT
        );
        assert_eq!(node.border_radius, BorderRadius::DEFAULT);
    }

    #[test]
    fn a_border_is_only_drawn_when_it_has_width() {
        // A color alone asks for nothing: Bevy's transparent default stays.
        let (world, scene) = mount_text(&one_node("ui.node", "border_color = \"#ff0000\"\n"));
        let entity = mounted(&world, &scene);
        assert_eq!(
            world.entity(entity).get::<BorderColor>().unwrap(),
            &BorderColor::DEFAULT
        );
        assert_eq!(
            world.entity(entity).get::<Node>().unwrap().border_radius,
            BorderRadius::DEFAULT
        );

        // Width and radius both reach the node; the color covers every side.
        let (world, scene) = mount_text(&one_node(
            "ui.node",
            "border_width = 2\nborder_color = \"#ff0000\"\ncorner_radius = 8\n",
        ));
        let entity = mounted(&world, &scene);
        let node = world.entity(entity).get::<Node>().unwrap();
        assert_eq!(node.border, UiRect::all(Val::Px(2.0)));
        assert_eq!(node.border_radius, BorderRadius::all(Val::Px(8.0)));
        let border_color = world.entity(entity).get::<BorderColor>().unwrap();
        assert_eq!(
            (
                border_color.top,
                border_color.right,
                border_color.bottom,
                border_color.left
            ),
            (
                hex("#ff0000"),
                hex("#ff0000"),
                hex("#ff0000"),
                hex("#ff0000")
            )
        );

        // A zero radius asks for nothing.
        let (world, scene) = mount_text(&one_node("ui.node", "corner_radius = 0\n"));
        let entity = mounted(&world, &scene);
        assert_eq!(
            world.entity(entity).get::<Node>().unwrap().border_radius,
            BorderRadius::DEFAULT
        );
    }

    #[test]
    fn text_becomes_a_ui_text() {
        let (world, mount) = mount_text(&one_node(
            "ui.text",
            "text = \"Hello\"\nsize = 32\ncolor = \"#e6edf3\"\nweight = \"bold\"\nitalic = true\nalign = \"center\"\n",
        ));
        let entity = mounted(&world, &mount);
        let reference = world.entity(entity);
        assert_eq!(reference.get::<Text>().unwrap().0, "Hello");
        let font = reference.get::<TextFont>().unwrap();
        assert_eq!(font.font_size, bevy::text::FontSize::Px(32.0));
        assert_eq!(font.weight, FontWeight::BOLD);
        assert_eq!(font.style, bevy::text::FontStyle::Italic);
        assert_eq!(reference.get::<TextColor>().unwrap().0, hex("#e6edf3"));
        assert_eq!(
            reference.get::<TextLayout>().unwrap().justify,
            bevy::text::Justify::Center
        );
    }

    #[test]
    fn text_defaults() {
        let (world, mount) = mount_text(&one_node("ui.text", "text = \"Hi\"\n"));
        let reference = world.entity(mounted(&world, &mount));
        let font = reference.get::<TextFont>().unwrap();
        assert_eq!(font.font_size, bevy::text::FontSize::Px(20.0));
        assert_eq!(font.weight, FontWeight::NORMAL);
        assert_eq!(font.style, bevy::text::FontStyle::Normal);
        assert_eq!(
            reference.get::<TextColor>().unwrap().0,
            ColorSpec::WHITE.color()
        );
        assert_eq!(
            reference.get::<TextLayout>().unwrap().justify,
            bevy::text::Justify::Left
        );
    }

    #[test]
    fn a_mistyped_key_is_named_and_the_node_is_dropped() {
        let (world, mount) = mount_text(&one_node("ui.text", "txt = \"Hello\"\n"));
        assert!(mount.nodes.is_empty());
        assert_eq!(mount.issues.len(), 1);
        // …and no entity carries a node reference: the node was not mounted
        // in a half-configured state.
        let mut world = world;
        assert!(world.query::<&SceneNodeRef>().iter(&world).next().is_none());
        let message = mount.issues[0].to_string();
        assert!(
            message.starts_with("invalid config: unknown field `txt`"),
            "{message}"
        );
        assert!(message.contains("`text`"), "{message}");
    }

    #[test]
    fn required_and_range_checked_keys() {
        let (_, mount) = mount_text(&one_node("ui.text", ""));
        assert!(mount.issues[0].to_string().contains("missing field `text`"));

        let (_, mount) = mount_text(&one_node("ui.text", "text = \"x\"\nsize = 0\n"));
        assert_eq!(
            mount.issues[0].to_string(),
            "`size` must be a positive number"
        );

        let (_, mount) = mount_text(&one_node("ui.node", "grow = -1\n"));
        assert_eq!(
            mount.issues[0].to_string(),
            "`grow` must be zero or a positive number"
        );

        let (_, mount) = mount_text(&one_node("ui.node", "background = \"red\"\n"));
        assert!(
            mount.issues[0]
                .to_string()
                .contains("`red` is not a CSS-style hex color")
        );
    }

    #[test]
    fn a_transform_on_an_interface_node_is_refused() {
        let (_, mount) = mount_text(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"ui.node\"\n[nodes.transform]\nx = 1.0\n",
        );
        assert!(mount.nodes.is_empty());
        assert_eq!(
            mount.issues[0].to_string(),
            "`transform` has no effect on interface nodes: layout positions them"
        );
    }

    #[test]
    fn a_top_level_interface_node_is_mounted_as_a_ui_root() {
        // Bevy only lays out a `Node` that has no parent, so the dispatcher
        // lifts a top-level interface node off the scene root and records
        // where the document put it instead.
        let (world, mount) = mount_text(&one_node("ui.node", "width = 10\nheight = 10\n"));
        let entity = mounted(&world, &mount);
        assert!(world.entity(entity).get::<ChildOf>().is_none());
        assert!(
            world
                .entity(entity)
                .get::<midori_plugin::SceneParent>()
                .is_some()
        );
    }

    #[test]
    fn children_of_a_container_are_its_ui_children() {
        let (world, mount) = mount_text(
            r#"
schema = 1
id = "t"
[[nodes]]
id = "panel"
kind = "ui.node"
[nodes.config]
direction = "column"
  [[nodes.children]]
  id = "title"
  kind = "ui.text"
  [nodes.children.config]
  text = "Title"
"#,
        );
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let (panel, title) = (mount.nodes["panel"], mount.nodes["title"]);
        assert_eq!(
            world.entity(title).get::<ChildOf>().unwrap().parent(),
            panel
        );
        assert!(world.entity(panel).get::<Node>().is_some());
        assert!(world.entity(title).get::<Node>().is_some());
        for entity in [panel, title] {
            assert_eq!(
                world.entity(entity).get::<SceneNodeRef>().unwrap().plugin,
                "midori-ui"
            );
        }
    }

    #[test]
    fn a_text_can_choose_its_font_by_file() {
        // A file that is not there is reported with its path, before any window.
        let scratch = std::env::temp_dir().join(format!("midori-font-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        let (_, mount) = mount_text_with_assets(
            &one_node("ui.text", "text = \"hi\"\nfont_file = \"missing.ttf\""),
            &scratch,
        );
        assert!(
            mount.issues[0].to_string().contains("missing.ttf"),
            "{:?}",
            mount.issues
        );

        // A file that is there mounts; a world with no asset server still
        // mounts, because the document alone has been checked.
        std::fs::write(scratch.join("present.ttf"), b"not a real font").unwrap();
        let (_, mount) = mount_text_with_assets(
            &one_node("ui.text", "text = \"hi\"\nfont_file = \"present.ttf\""),
            &scratch,
        );
        assert!(mount.is_clean(), "{:?}", mount.issues);
        std::fs::remove_dir_all(&scratch).unwrap();

        // No key at all draws in the font compiled into the engine.
        let (world, mount) = mount_text(&one_node("ui.text", "text = \"hi\""));
        let font = &world
            .entity(mounted(&world, &mount))
            .get::<TextFont>()
            .unwrap()
            .font;
        assert!(format!("{font:?}").contains("Handle"), "{font:?}");
        // A family name is not a way to choose a font: it would depend on the
        // host, and a name the host does not know draws nothing.
        let (_, mount) = mount_text(&one_node(
            "ui.text",
            "text = \"hi\"\nfont = \"DejaVu Sans\"",
        ));
        assert_eq!(mount.issues.len(), 1);
        assert!(
            mount.issues[0].to_string().contains("font"),
            "{:?}",
            mount.issues
        );
    }
    // ---- changing a node where it stands ----------------------------------

    #[test]
    fn a_container_that_stops_asking_for_a_border_and_a_background_loses_them_where_it_stands() {
        let was_text = one_node(
            "ui.node",
            "background = \"#ff0000\"\nborder_width = 2\nborder_color = \"#00ff00\"\n",
        );
        let (mut world, mount) = mount_text(&was_text);
        let entity = mounted(&world, &mount);
        assert!(world.entity(entity).get::<BackgroundColor>().is_some());
        assert!(world.entity(entity).get::<BorderColor>().is_some());
        let was = SceneDocument::parse(&was_text).unwrap();
        let now = SceneDocument::parse(&one_node("ui.node", "width = \"50%\"\n")).unwrap();

        let answer = UiPlugin::new()
            .refresh(
                &was.nodes[0],
                &now.nodes[0],
                &mut RefreshCtx::for_entity(&mut world.get_entity_mut(entity).unwrap()),
            )
            .unwrap();

        assert_eq!(answer, Refreshed::Applied);
        // A background is drawn for as long as the component is on the node,
        // so no longer asking for one has to take it off.
        assert!(world.entity(entity).get::<BackgroundColor>().is_none());
        assert!(world.entity(entity).get::<BorderColor>().is_none());
        assert_eq!(
            world.entity(entity).get::<Node>().unwrap().width,
            Val::Percent(50.0)
        );

        // And asking again puts it back.
        let answer = UiPlugin::new()
            .refresh(
                &now.nodes[0],
                &was.nodes[0],
                &mut RefreshCtx::for_entity(&mut world.get_entity_mut(entity).unwrap()),
            )
            .unwrap();
        assert_eq!(answer, Refreshed::Applied);
        assert_eq!(
            world.entity(entity).get::<BackgroundColor>().unwrap(),
            &BackgroundColor(hex("#ff0000"))
        );
        assert!(world.entity(entity).get::<BorderColor>().is_some());
    }

    #[test]
    fn text_is_changed_where_it_stands() {
        let was_text = one_node(
            "ui.text",
            "text = \"Hello\"\nsize = 20\ncolor = \"#e6edf3\"\n",
        );
        let (mut world, mount) = mount_text(&was_text);
        let entity = mounted(&world, &mount);
        let was = SceneDocument::parse(&was_text).unwrap();
        let now = SceneDocument::parse(&one_node(
            "ui.text",
            "text = \"Goodbye\"\nsize = 32\ncolor = \"#ff0000\"\nweight = \"bold\"\nitalic = true\n",
        ))
        .unwrap();

        let answer = UiPlugin::new()
            .refresh(
                &was.nodes[0],
                &now.nodes[0],
                &mut RefreshCtx::for_entity(&mut world.get_entity_mut(entity).unwrap()),
            )
            .unwrap();

        assert_eq!(answer, Refreshed::Applied);
        assert_eq!(world.entity(entity).get::<Text>().unwrap().0, "Goodbye");
        let font = world.entity(entity).get::<TextFont>().unwrap();
        assert_eq!(font.font_size, FontSize::Px(32.0));
        assert_eq!(font.weight, FontWeight::BOLD);
        assert_eq!(font.style, FontStyle::Italic);
        assert_eq!(
            world.entity(entity).get::<TextColor>().unwrap().0,
            hex("#ff0000")
        );
    }

    #[test]
    fn text_that_cannot_be_shown_is_refused_by_the_refresh_and_left_as_it_was() {
        let was_text = one_node("ui.text", "text = \"Hello\"\nsize = 20\n");
        let (mut world, mount) = mount_text(&was_text);
        let entity = mounted(&world, &mount);
        let was = SceneDocument::parse(&was_text).unwrap();
        let now = SceneDocument::parse(&one_node("ui.text", "text = \"Hi\"\nsize = -1\n")).unwrap();

        let refused = UiPlugin::new().refresh(
            &was.nodes[0],
            &now.nodes[0],
            &mut RefreshCtx::for_entity(&mut world.get_entity_mut(entity).unwrap()),
        );

        assert!(refused.unwrap_err().to_string().contains("size"));
        assert_eq!(world.entity(entity).get::<Text>().unwrap().0, "Hello");
    }
}
