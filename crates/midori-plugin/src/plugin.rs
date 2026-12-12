//! The scene plugin trait and the registry that routes kinds to plugins.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use bevy::app::App;

use midori_scene::SceneNode;

use crate::error::MountError;
use crate::manifest::{KindSpec, ManifestError, PluginManifest, Space};
use crate::mount::{MountCtx, RefreshCtx, Refreshed};

/// A plugin: the interpreter of some part of the fixed scene configuration.
///
/// A plugin declares, in its manifest, the scene node kinds it owns, and
/// [`mount`](Self::mount) is called once for every scene node of one of those
/// kinds. The plugin reads the node's raw configuration — refusing the node
/// with a [`MountError`] when it is wrong — and renders the node through
/// [`MountCtx`]. Adding a plugin is how a scene vocabulary grows; the engine
/// does not change.
///
/// # What goes away, and when
///
/// A scene shown while it is being edited is taken out and mounted again
/// after every change. What goes out is the node's entity and everything
/// below it, so **everything a plugin spawns has to hang under the node
/// entity** ([`MountCtx::with_children`]): an entity spawned loose into the
/// world through [`MountCtx::world_scope`] would outlive its node. State that
/// is not an entity — a voice, a handle, an entry in a resource — is the
/// plugin's own to release when its node goes; Bevy says which nodes went
/// through `RemovedComponents<SceneNodeRef>`, which is what
/// [`ScenePlugin::build`] is for.
pub trait ScenePlugin: Send + Sync + 'static {
    /// The plugin's manifest, which names the kinds the plugin owns.
    fn manifest(&self) -> &PluginManifest;

    /// Renders one scene node of a kind this plugin owns.
    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError>;

    /// Applies a changed configuration to a node this plugin has already
    /// mounted, where it stands.
    ///
    /// Called when a scene shown while it is being edited has a node whose
    /// `config` changed (`was` is what it showed, `now` is what it should).
    /// The node keeps its entity, the transform the dispatcher gave it and
    /// its scene children; through [`RefreshCtx`] the plugin replaces what it
    /// put there. A plugin that returns [`Refreshed::Applied`] promises the
    /// node now shows `now` — everything it would have made of `now` had it
    /// mounted it fresh.
    ///
    /// The default is [`Refreshed::NeedsMount`]: the node and everything
    /// under it are mounted again, which is always right and only less
    /// steady. An error means `now` cannot be shown at all: the node is left
    /// out and the error is reported, as a refused mount is.
    fn refresh(
        &self,
        _was: &SceneNode,
        _now: &SceneNode,
        _ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        Ok(Refreshed::NeedsMount)
    }

    /// Adds what the plugin needs at run time — a system that finishes work
    /// an asset load started, for instance — to the application.
    ///
    /// Called once, before the scene is mounted. A plugin that needs nothing
    /// beyond [`ScenePlugin::mount`] leaves this alone; that is why adding a
    /// plugin still does not touch the engine.
    fn build(&self, _app: &mut App) {}

    /// The files this node's configuration names, as `(config key, path)`.
    ///
    /// This is what a content pipeline needs and what the engine itself never
    /// does: the plugin that owns a kind is the only thing that knows which of
    /// its config keys are *files*, so it says so here and a packer can collect,
    /// check, copy **and rewrite** them without knowing a single kind by name.
    /// The key is returned with the value because cooking a document means
    /// replacing the value where the document holds it.
    ///
    /// The paths are relative to the scene's own directory, exactly as written —
    /// resolving them is the caller's job, because a pack does not live beside
    /// the scene.
    ///
    /// A plugin that reads no files leaves this alone.
    fn files(&self, _node: &SceneNode) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Whether the plugin owns `kind`, going by its manifest.
    fn owns(&self, kind: &str) -> bool {
        self.manifest().kinds().iter().any(|spec| spec.kind == kind)
    }

    /// The human-readable title of the plugin for `locale`, falling back to
    /// the un-localized description and then the plugin id.
    fn title(&self, locale: &str) -> &str {
        self.manifest()
            .title_i18n
            .get(locale)
            .map(String::as_str)
            .or(self.manifest().description.as_deref())
            .unwrap_or(&self.manifest().id)
    }
}

/// One kind a registry can interpret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindInfo<'a> {
    /// The kind.
    pub kind: &'a str,
    /// The id of the plugin that owns it.
    pub plugin: &'a str,
    /// What the kind produces, from the owning plugin's manifest.
    pub summary: &'a str,
    /// The space nodes of this kind live in.
    pub space: Space,
}

/// Why a plugin could not join a registry.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// The plugin's manifest breaks a manifest rule.
    #[error(transparent)]
    InvalidManifest(#[from] ManifestError),
    /// Another plugin with the same id is already registered.
    #[error("plugin `{id}` is already registered")]
    DuplicatePlugin {
        /// The duplicated plugin id.
        id: String,
    },
    /// Another plugin already owns the kind.
    #[error("kind `{kind}` is already owned by plugin `{owner}`")]
    DuplicateKind {
        /// The contested kind.
        kind: String,
        /// The plugin that registered it first.
        owner: String,
    },
}

/// The set of plugins a scene is mounted with, routing each kind to the one
/// plugin that owns it.
///
/// Cheap to clone: a registry is a list of shared plugin handles and a map, so
/// a caller that needs one per frame (a renderer taking many pictures of one
/// scene) does not rebuild the plugins each time.
#[derive(Clone)]
pub struct PluginRegistry {
    plugins: Vec<Arc<dyn ScenePlugin>>,
    owner: BTreeMap<String, usize>,
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::empty()
    }
}

impl fmt::Debug for PluginRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        for plugin in &self.plugins {
            list.entry(&plugin.manifest().id);
        }
        list.finish()
    }
}

impl PluginRegistry {
    /// The plugins, in the order they were registered.
    pub fn plugins(&self) -> impl Iterator<Item = &Arc<dyn ScenePlugin>> {
        self.plugins.iter()
    }

    /// A registry with no plugins.
    pub const fn empty() -> Self {
        Self {
            plugins: Vec::new(),
            owner: BTreeMap::new(),
        }
    }

    /// Registers a plugin. The manifest is validated again here, so a plugin
    /// assembled by hand cannot bypass the manifest rules.
    pub fn register(&mut self, plugin: impl ScenePlugin + 'static) -> Result<(), RegistryError> {
        self.register_shared(Arc::new(plugin))
    }

    /// Registers a plugin that is already shared.
    pub fn register_shared(&mut self, plugin: Arc<dyn ScenePlugin>) -> Result<(), RegistryError> {
        plugin.manifest().validate()?;
        let id = plugin.manifest().id.clone();
        let next = self.plugins.len();
        if self.plugins.iter().any(|other| other.manifest().id == id) {
            return Err(RegistryError::DuplicatePlugin { id });
        }
        for (kind, index) in &self.owner {
            if plugin.owns(kind) {
                return Err(RegistryError::DuplicateKind {
                    kind: kind.clone(),
                    owner: self.plugins[*index].manifest().id.clone(),
                });
            }
        }
        for spec in plugin.manifest().kinds() {
            self.owner.insert(spec.kind.clone(), next);
        }
        self.plugins.push(plugin);
        Ok(())
    }

    /// The number of registered plugins.
    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    /// Whether no plugin is registered.
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    /// Every registered plugin, in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &dyn ScenePlugin> {
        self.plugins.iter().map(Arc::as_ref)
    }

    /// The plugin with the given id.
    pub fn get(&self, id: &str) -> Option<&dyn ScenePlugin> {
        self.plugins
            .iter()
            .map(Arc::as_ref)
            .find(|plugin| plugin.manifest().id == id)
    }

    /// The one plugin that owns `kind`.
    pub fn kind_owner(&self, kind: &str) -> Option<&dyn ScenePlugin> {
        self.owner
            .get(kind)
            .map(|&index| self.plugins[index].as_ref())
    }

    /// The manifest entry for `kind`, from the plugin that owns it.
    pub fn kind_spec(&self, kind: &str) -> Option<&KindSpec> {
        let index = *self.owner.get(kind)?;
        self.plugins[index]
            .manifest()
            .kinds()
            .iter()
            .find(|spec| spec.kind == kind)
    }

    /// The space `kind` lives in, when a plugin owns it.
    pub fn space_of(&self, kind: &str) -> Option<Space> {
        self.kind_spec(kind).map(|spec| spec.space)
    }

    /// Every kind the registry can interpret, sorted by kind.
    pub fn kinds(&self) -> impl Iterator<Item = KindInfo<'_>> {
        self.owner.iter().map(|(kind, &index)| {
            let plugin = self.plugins[index].as_ref();
            KindInfo {
                kind: kind.as_str(),
                plugin: plugin.manifest().id.as_str(),
                summary: self
                    .kind_spec(kind)
                    .map(|spec| spec.summary.as_str())
                    .unwrap_or_default(),
                space: self.space_of(kind).unwrap_or_default(),
            }
        })
    }

    /// The kinds the registry can interpret as one comma-separated list, for
    /// error messages.
    pub fn available_kinds(&self) -> String {
        if self.owner.is_empty() {
            return "none: no plugin is registered".into();
        }
        self.owner.keys().cloned().collect::<Vec<_>>().join(", ")
    }
}

/// Test doubles shared by this crate's tests: plugins defined in the test
/// crate itself, standing in for a third-party plugin the engine has never
/// heard of.
#[cfg(test)]
pub(crate) mod test_support {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use bevy::ecs::prelude::Component;

    use super::*;

    /// What a [`FakePlugin`] leaves on every node it mounts.
    #[derive(Component, Debug, Clone, PartialEq, Eq)]
    pub struct Probe(pub &'static str);

    pub const CARDS: &str = "id = \"cards\"\nversion = \"0.1.0\"\nprovider = \"test\"\nform = \"scene.native\"\n\
[[scene.kinds]]\nkind = \"card.stack\"\nsummary = \"Stacks cards.\"\n\
[[scene.kinds]]\nkind = \"card.label\"\nsummary = \"Labels.\"\n";
    pub const SHAPES: &str = "id = \"shapes\"\nversion = \"0.1.0\"\nprovider = \"test\"\nform = \"scene.native\"\n\
[[scene.kinds]]\nkind = \"glyph.rect\"\nsummary = \"Draws rectangles.\"\n";
    /// A plugin whose kinds live in the interface space.
    pub const HUD: &str = "id = \"hud\"\nversion = \"0.1.0\"\nprovider = \"test\"\nform = \"scene.native\"\n\
[[scene.kinds]]\nkind = \"hud.frame\"\nsummary = \"Frames readouts.\"\nspace = \"interface\"\n\
[[scene.kinds]]\nkind = \"hud.readout\"\nsummary = \"Shows values.\"\nspace = \"interface\"\n";

    /// How a [`FakePlugin`] behaves in `mount`.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub enum Behaviour {
        /// Mark the node and leave child mounting to the dispatcher.
        #[default]
        Plain,
        /// Refuse the node.
        Refuse,
        /// Mark the node and mount only its first child by hand.
        ManualSubset,
        /// Mark the node, report a non-fatal issue, and keep it.
        ReportAndContinue,
        /// Mount the children, then refuse the node anyway.
        MountThenRefuse,
        /// Mark the node and add an entity of the plugin's own under it.
        OwnChild,
        /// Mark the node with the space the plugin was told it lives in.
        AnnounceSpace,
    }

    /// A plugin built from manifest text, so tests can invent whole plugins.
    pub struct FakePlugin {
        /// The manifest the plugin presents.
        pub manifest: PluginManifest,
        /// The marker left on mounted nodes.
        pub marker: &'static str,
        /// What `mount` does.
        pub behaviour: Behaviour,
    }

    /// The text `AnnounceSpace` marks a node with, leaked so it can live in a
    /// `Probe`. Only ever called with one of two literals.
    fn ctx_space_marker(space: &str) -> &'static str {
        match space {
            "world" => "space:world",
            _ => "space:interface",
        }
    }

    impl FakePlugin {
        /// A `Plain` plugin owning the kinds in `manifest`.
        pub fn new(manifest: &str, marker: &'static str) -> Self {
            Self {
                manifest: PluginManifest::parse(manifest).unwrap(),
                marker,
                behaviour: Behaviour::Plain,
            }
        }
    }

    impl ScenePlugin for FakePlugin {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }

        fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
            match self.behaviour {
                Behaviour::Plain => {
                    ctx.insert(Probe(self.marker));
                }
                Behaviour::Refuse => return Err(MountError::config(node, "refused by test")),
                Behaviour::ManualSubset => {
                    ctx.insert(Probe(self.marker));
                    if let Some(first) = node.children.first() {
                        ctx.mount_children(std::slice::from_ref(first));
                    }
                }
                Behaviour::ReportAndContinue => {
                    ctx.insert(Probe(self.marker));
                    ctx.report(MountError::config(node, "reported but mounted"));
                }
                Behaviour::MountThenRefuse => {
                    ctx.mount_children(&node.children);
                    return Err(MountError::config(node, "refused after mounting"));
                }
                Behaviour::AnnounceSpace => {
                    let space = match ctx.space() {
                        Space::World => "world",
                        Space::Interface => "interface",
                    };
                    ctx.insert(Probe(ctx_space_marker(space)));
                }
                Behaviour::OwnChild => {
                    ctx.insert(Probe(self.marker));
                    ctx.with_children(|children| {
                        children.spawn(Probe("own"));
                    });
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::test_support::{CARDS, FakePlugin, HUD, SHAPES};
    use super::*;

    #[test]
    fn registers_and_routes_each_kind_to_its_one_owner() {
        let mut registry = PluginRegistry::empty();
        assert!(registry.is_empty());
        registry.register(FakePlugin::new(CARDS, "cards")).unwrap();
        registry
            .register(FakePlugin::new(SHAPES, "shapes"))
            .unwrap();

        assert_eq!(registry.len(), 2);
        assert_eq!(
            registry.get("cards").map(|p| p.manifest().id.as_str()),
            Some("cards")
        );
        assert!(registry.get("nope").is_none());
        assert_eq!(
            registry
                .kind_owner("card.label")
                .map(|p| p.manifest().id.as_str()),
            Some("cards")
        );
        assert!(registry.kind_owner("card.missing").is_none());
        assert!(registry.kind_owner("ui.node").is_none());

        let listed: Vec<(&str, &str, &str)> = registry
            .kinds()
            .map(|k| (k.kind, k.plugin, k.summary))
            .collect();
        assert_eq!(
            listed,
            [
                ("card.label", "cards", "Labels."),
                ("card.stack", "cards", "Stacks cards."),
                ("glyph.rect", "shapes", "Draws rectangles."),
            ]
        );
        assert_eq!(
            registry.available_kinds(),
            "card.label, card.stack, glyph.rect"
        );
        assert_eq!(format!("{registry:?}"), "[\"cards\", \"shapes\"]");
    }

    #[test]
    fn a_kind_says_which_space_it_lives_in() {
        let mut registry = PluginRegistry::empty();
        registry
            .register(FakePlugin::new(SHAPES, "shapes"))
            .unwrap();
        registry.register(FakePlugin::new(HUD, "hud")).unwrap();
        assert_eq!(registry.space_of("glyph.rect"), Some(Space::World));
        assert_eq!(registry.space_of("hud.frame"), Some(Space::Interface));
        assert_eq!(registry.space_of("hud.readout"), Some(Space::Interface));
        assert_eq!(registry.space_of("nope.nope"), None);
        assert_eq!(registry.kind_spec("nope.nope"), None);
        assert_eq!(
            registry
                .kind_spec("hud.frame")
                .map(|spec| spec.summary.as_str()),
            Some("Frames readouts.")
        );
        let spaces: Vec<(&str, Space)> = registry
            .kinds()
            .map(|info| (info.kind, info.space))
            .collect();
        assert_eq!(
            spaces,
            [
                ("glyph.rect", Space::World),
                ("hud.frame", Space::Interface),
                ("hud.readout", Space::Interface),
            ]
        );
    }

    #[test]
    fn an_empty_registry_says_so() {
        let registry = PluginRegistry::default();
        assert_eq!(registry.available_kinds(), "none: no plugin is registered");
        assert_eq!(registry.kinds().count(), 0);
    }

    #[test]
    fn the_same_plugin_cannot_be_registered_twice() {
        let mut registry = PluginRegistry::empty();
        registry.register(FakePlugin::new(CARDS, "cards")).unwrap();
        match registry.register(FakePlugin::new(CARDS, "cards-again")) {
            Err(RegistryError::DuplicatePlugin { id }) => assert_eq!(id, "cards"),
            other => panic!("expected DuplicatePlugin, got {other:?}"),
        }
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn two_plugins_cannot_own_one_kind() {
        let mut registry = PluginRegistry::empty();
        registry.register(FakePlugin::new(CARDS, "cards")).unwrap();
        let mut rival = CARDS.replacen("id = \"cards\"", "id = \"rival\"", 1);
        rival = rival.replacen("card.stack", "other.stack", 1).replacen(
            "Stacks cards.",
            "Stacks other things.",
            1,
        );
        match registry.register(FakePlugin::new(&rival, "rival")) {
            Err(RegistryError::DuplicateKind { kind, owner }) => {
                assert_eq!((kind.as_str(), owner.as_str()), ("card.label", "cards"));
            }
            other => panic!("expected DuplicateKind, got {other:?}"),
        }
        // The rival did not get in, and the first owner kept its kinds.
        assert!(registry.get("rival").is_none());
        assert_eq!(
            registry
                .kind_owner("card.label")
                .map(|p| p.manifest().id.as_str()),
            Some("cards")
        );
    }

    #[test]
    fn a_hand_built_manifest_cannot_bypass_the_rules() {
        let mut manifest = PluginManifest::parse(SHAPES).unwrap();
        manifest.scene.kinds.clear();
        let mut plugin = FakePlugin::new(SHAPES, "shapes");
        plugin.manifest = manifest;
        match PluginRegistry::empty().register(plugin) {
            Err(RegistryError::InvalidManifest(_)) => {}
            other => panic!("expected InvalidManifest, got {other:?}"),
        }
    }

    #[test]
    fn title_prefers_the_locale_then_the_description_then_the_id() {
        let plugin = FakePlugin::new(CARDS, "cards");
        assert_eq!(plugin.title("en"), "cards");
        assert!(plugin.owns("card.stack"));
        assert!(!plugin.owns("glyph.rect"));
        assert!(!plugin.owns("card"));

        let mut localized = CARDS.to_owned();
        localized.insert_str(0, "description = \"Card widgets.\"\n");
        localized.push_str("\n[title_i18n]\n\"zh-Hans\" = \"卡片\"\n");
        let plugin = FakePlugin::new(&localized, "cards");
        assert_eq!(plugin.title("zh-Hans"), "卡片");
        assert_eq!(plugin.title("ja"), "Card widgets.");
    }

    #[test]
    fn a_registry_is_shareable_across_threads_like_a_resource() {
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<PluginRegistry>();
    }
}
