//! The plugin manifest: an `akivili.plugin.toml` (schema 1) plus a scene section.
//!
//! The manifest takes after akivili's plugin manifest and keeps its rules for
//! every shared field: `schema` must be `1` (the forward-compatibility
//! tripwire), `id` matches `^[a-z0-9][a-z0-9-]*$`, `version` is SemVer, and
//! `title_i18n` / `description_i18n` are locale-keyed maps. Keys this crate
//! does not type — including akivili's own `[[resources]]`, `[[agents]]` or
//! `capabilities` sections — are kept verbatim in [`PluginManifest::extra`]
//! rather than rejected, so a manifest stays loadable by an akivili host.
//!
//! What midori adds is the idea that makes a plugin a *scene* plugin:
//! the `[[scene.kinds]]` table names the scene node kinds the plugin
//! interprets. A scene document may use exactly those kinds, and the plugin
//! is handed the raw configuration of each such node to render.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};

/// The manifest file every plugin ships.
pub const MANIFEST_FILE: &str = "akivili.plugin.toml";

/// The manifest schema generation this crate speaks; any other value is
/// refused.
pub const MANIFEST_SCHEMA: u32 = 1;

/// The wire spelling of the statically linked plugin form.
pub const NATIVE_FORM: &str = "scene.native";

/// How a host loads and runs a plugin.
///
/// akivili's `form` is a closed vocabulary and none of its forms describes a
/// plugin compiled into the engine, which is how every midori plugin is
/// shipped today. [`PluginForm::SceneNative`] is that bootstrap form; the
/// akivili WASM-component form is the planned dynamic path and is refused
/// with an explanation until it is implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum PluginForm {
    /// A plugin statically linked into the engine binary.
    #[serde(rename = "scene.native")]
    SceneNative,
}

impl PluginForm {
    /// The wire spelling of the form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SceneNative => NATIVE_FORM,
        }
    }
}

impl fmt::Display for PluginForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PluginForm {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = String::deserialize(deserializer)?;
        match wire.as_str() {
            NATIVE_FORM => Ok(Self::SceneNative),
            "wasm.component" => Err(serde::de::Error::custom(
                "plugin form `wasm.component` is not supported yet: midori loads statically \
                 linked `scene.native` plugins today, and the akivili WASM-component form is \
                 the planned dynamic path",
            )),
            other => Err(serde::de::Error::custom(format!(
                "unknown plugin form `{other}`: midori speaks `{NATIVE_FORM}`"
            ))),
        }
    }
}

/// The space a kind of node lives in.
///
/// The space is what tells the dispatcher how to hang a node on its parent.
/// World nodes take their place from their `[transform]` and inherit it from
/// their parent. Interface nodes are positioned by layout instead, and a UI
/// tree has to be rooted somewhere Bevy treats as a root: so an interface node
/// whose parent is not an interface node is mounted as a UI root (see
/// [`mount`](crate::mount)).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Space {
    /// Placed in world space: the scene's own coordinate system.
    #[default]
    World,
    /// Laid out on the window, around the world.
    Interface,
}

/// One scene node kind a plugin interprets.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KindSpec {
    /// The kind, such as `ui.node`: dot-separated lowercase segments with a
    /// namespace.
    pub kind: String,
    /// One sentence on what the kind produces, for tooling and listings.
    pub summary: String,
    /// The space nodes of this kind live in; world space unless said.
    #[serde(default)]
    pub space: Space,
}

/// The midori extension of the manifest: the kinds the plugin owns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SceneSection {
    /// The scene node kinds this plugin interprets; never empty.
    pub kinds: Vec<KindSpec>,
}

/// A parsed plugin manifest.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct PluginManifest {
    /// Manifest schema generation; must equal [`MANIFEST_SCHEMA`]. Defaults to
    /// `1` when the manifest does not say, as akivili's manifest does.
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// Plugin id, `^[a-z0-9][a-z0-9-]*$`, unique within a registry.
    pub id: String,
    /// SemVer.
    pub version: String,
    /// Who ships the plugin.
    pub provider: String,
    /// The un-localized description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// How a host loads and runs the plugin.
    pub form: PluginForm,
    /// Localized titles keyed by locale tag.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub title_i18n: BTreeMap<String, String>,
    /// Localized descriptions keyed by locale tag.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub description_i18n: BTreeMap<String, String>,
    /// The scene node kinds the plugin interprets.
    #[serde(default)]
    pub scene: SceneSection,
    /// Every manifest key this crate does not type, kept verbatim.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// Why a manifest could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// The text is not valid TOML for the manifest shape.
    #[error("plugin manifest is not valid: {source}")]
    Parse {
        /// The underlying failure.
        #[source]
        source: toml::de::Error,
    },
    /// The manifest parses but breaks a manifest rule.
    #[error("plugin manifest `{plugin}`: {reason}")]
    Invalid {
        /// The plugin id when the manifest carried a usable one, else `?`.
        plugin: String,
        /// The rule that was broken.
        reason: String,
    },
}

const ID_RULE: &str = "lowercase letters, digits and hyphens, starting with a letter or digit";

fn default_schema() -> u32 {
    MANIFEST_SCHEMA
}

fn is_id(value: &str) -> bool {
    let mut chars = value.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_kind(value: &str) -> bool {
    value.split('.').count() >= 2 && value.split('.').all(is_id)
}

impl PluginManifest {
    /// Parses and validates manifest text.
    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        let manifest: Self =
            toml::from_str(text).map_err(|source| ManifestError::Parse { source })?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Checks the manifest rules.
    pub fn validate(&self) -> Result<(), ManifestError> {
        let invalid = |reason: String| ManifestError::Invalid {
            plugin: if is_id(&self.id) {
                self.id.clone()
            } else {
                "?".into()
            },
            reason,
        };

        if self.schema != MANIFEST_SCHEMA {
            return Err(invalid(format!(
                "unsupported schema {} (this engine speaks schema {MANIFEST_SCHEMA})",
                self.schema
            )));
        }
        if !is_id(&self.id) {
            return Err(invalid(format!("id `{}` is not {ID_RULE}", self.id)));
        }
        if semver::Version::parse(&self.version).is_err() {
            return Err(invalid(format!("version `{}` is not SemVer", self.version)));
        }
        if self.provider.trim().is_empty() {
            return Err(invalid("provider must not be empty".into()));
        }
        if self.scene.kinds.is_empty() {
            return Err(invalid(
                "a scene plugin must own at least one kind (`[[scene.kinds]]`)".into(),
            ));
        }

        let mut seen = BTreeMap::new();
        for spec in &self.scene.kinds {
            if !is_kind(&spec.kind) {
                return Err(invalid(format!(
                    "kind `{}` is not namespaced (expected `<namespace>.<name>`, {ID_RULE} per segment)",
                    spec.kind
                )));
            }
            if spec.summary.trim().is_empty() {
                return Err(invalid(format!(
                    "kind `{}` has an empty summary",
                    spec.kind
                )));
            }
            if seen.insert(spec.kind.as_str(), ()).is_some() {
                return Err(invalid(format!(
                    "kind `{}` is declared more than once",
                    spec.kind
                )));
            }
        }
        for locale in self.title_i18n.keys().chain(self.description_i18n.keys()) {
            if locale.trim().is_empty() {
                return Err(invalid("locale keys must not be empty".into()));
            }
        }
        Ok(())
    }

    /// The scene node kinds the plugin interprets.
    pub fn kinds(&self) -> &[KindSpec] {
        &self.scene.kinds
    }
}

/// Parses the manifest text a plugin compiled in with `include_str!`.
///
/// # Panics
///
/// If `text` is not a valid manifest. The text is a constant compiled into the
/// plugin and covered by that plugin's tests, so a panic here is a build-time
/// mistake and not a runtime condition.
#[expect(
    clippy::expect_used,
    reason = "bundled manifest text is covered by tests"
)]
pub fn bundled_manifest(text: &'static str) -> PluginManifest {
    PluginManifest::parse(text).expect("the bundled plugin manifest is valid")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    const MANIFEST: &str = r#"
schema = 1
id = "midori-ui"
version = "0.1.0"
provider = "official"
description = "Interface nodes."
form = "scene.native"

[title_i18n]
"en" = "Interface"
"zh-Hans" = "界面"

[[scene.kinds]]
kind = "ui.node"
summary = "A flexbox container."

[[scene.kinds]]
kind = "ui.text"
summary = "A single run of text."

[[resources]]
kind = "webui.page-type"
name = "shell"
"#;

    fn invalid(text: &str) -> String {
        match PluginManifest::parse(text) {
            Err(ManifestError::Invalid { reason, .. }) => reason,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn parses_the_scene_extension_and_keeps_akivili_sections() {
        let manifest = PluginManifest::parse(MANIFEST).unwrap();
        assert_eq!(manifest.form, PluginForm::SceneNative);
        assert_eq!(manifest.form.as_str(), "scene.native");
        assert_eq!(manifest.title_i18n["zh-Hans"], "界面");
        let kinds: Vec<&str> = manifest.kinds().iter().map(|k| k.kind.as_str()).collect();
        assert_eq!(kinds, ["ui.node", "ui.text"]);
        assert_eq!(
            manifest.extra["resources"][0]["name"].as_str(),
            Some("shell")
        );
    }

    #[test]
    fn a_kind_declares_its_space_and_defaults_to_the_world() {
        let manifest = PluginManifest::parse(MANIFEST).unwrap();
        assert_eq!(manifest.kinds()[0].space, Space::World);

        let interface = MANIFEST.replacen(
            "kind = \"ui.node\"\nsummary = \"A flexbox container.\"",
            "kind = \"ui.node\"\nsummary = \"A flexbox container.\"\nspace = \"interface\"",
            1,
        );
        let manifest = PluginManifest::parse(&interface).unwrap();
        assert_eq!(manifest.kinds()[0].space, Space::Interface);
        assert_eq!(manifest.kinds()[1].space, Space::World);

        // It round-trips…
        let text = toml::to_string(&manifest).unwrap();
        assert_eq!(PluginManifest::parse(&text).unwrap(), manifest);
        // …and nothing else is a space.
        match PluginManifest::parse(&interface.replace("interface", "screen")) {
            Err(ManifestError::Parse { source }) => {
                assert!(source.to_string().contains("screen"), "{source}");
            }
            other => panic!("expected the space to be refused, got {other:?}"),
        }
    }

    #[test]
    fn unknown_form_is_refused_with_a_reason() {
        let ManifestError::Parse { source } = PluginManifest::parse(
            "id = \"p\"\nversion = \"1.0.0\"\nprovider = \"x\"\nform = \"web.vue-module\"\n[[scene.kinds]]\nkind = \"a.b\"\nsummary = \"s.\"\n",
        )
        .unwrap_err() else {
            panic!("expected a parse error");
        };
        assert!(
            source
                .to_string()
                .contains("unknown plugin form `web.vue-module`"),
            "{source}"
        );

        let ManifestError::Parse { source } = PluginManifest::parse(
            "id = \"p\"\nversion = \"1.0.0\"\nprovider = \"x\"\nform = \"wasm.component\"\n[[scene.kinds]]\nkind = \"a.b\"\nsummary = \"s.\"\n",
        )
        .unwrap_err() else {
            panic!("expected a parse error");
        };
        assert!(source.to_string().contains("not supported yet"), "{source}");
    }

    #[test]
    fn rules() {
        assert_eq!(
            invalid(&MANIFEST.replacen("schema = 1", "schema = 2", 1)),
            "unsupported schema 2 (this engine speaks schema 1)"
        );
        assert_eq!(
            invalid(&MANIFEST.replacen("id = \"midori-ui\"", "id = \"Midori_UI\"", 1)),
            "id `Midori_UI` is not lowercase letters, digits and hyphens, starting with a letter or digit"
        );
        assert_eq!(
            invalid(&MANIFEST.replacen("version = \"0.1.0\"", "version = \"0.1\"", 1)),
            "version `0.1` is not SemVer"
        );
        assert_eq!(
            invalid(&MANIFEST.replacen("provider = \"official\"", "provider = \" \"", 1)),
            "provider must not be empty"
        );
        assert_eq!(
            invalid(&MANIFEST.replacen("kind = \"ui.text\"", "kind = \"text\"", 1)),
            "kind `text` is not namespaced (expected `<namespace>.<name>`, lowercase letters, digits and hyphens, starting with a letter or digit per segment)"
        );
        assert_eq!(
            invalid(&MANIFEST.replacen(
                "summary = \"A single run of text.\"",
                "summary = \" \"",
                1
            )),
            "kind `ui.text` has an empty summary"
        );
        let dup = MANIFEST.replacen("kind = \"ui.text\"", "kind = \"ui.node\"", 1);
        assert_eq!(invalid(&dup), "kind `ui.node` is declared more than once");
    }

    #[test]
    fn a_scene_plugin_needs_a_kind() {
        // A missing `scene` section and an explicitly empty one are the same
        // defect: the manifest parses, and validation names it.
        for text in [
            "id = \"p\"\nversion = \"1.0.0\"\nprovider = \"x\"\nform = \"scene.native\"\n",
            "id = \"p\"\nversion = \"1.0.0\"\nprovider = \"x\"\nform = \"scene.native\"\n[scene]\nkinds = []\n",
        ] {
            match PluginManifest::parse(text) {
                Err(ManifestError::Invalid { plugin, reason }) => {
                    assert_eq!(plugin, "p");
                    assert_eq!(
                        reason,
                        "a scene plugin must own at least one kind (`[[scene.kinds]]`)"
                    );
                }
                other => panic!("expected Invalid for {text:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_unusable_id_does_not_panic_in_error_messages() {
        match PluginManifest::parse(
            "id = \"\"\nversion = \"1.0.0\"\nprovider = \"x\"\nform = \"scene.native\"\n[[scene.kinds]]\nkind = \"a.b\"\nsummary = \"s.\"\n",
        ) {
            Err(ManifestError::Invalid { plugin, reason }) => {
                assert_eq!(plugin, "?");
                assert!(reason.starts_with("id `` is not"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn unknown_keys_inside_the_scene_section_are_refused() {
        let ManifestError::Parse { source } = PluginManifest::parse(
            "id = \"p\"\nversion = \"1.0.0\"\nprovider = \"x\"\nform = \"scene.native\"\n[[scene.kinds]]\nkind = \"a.b\"\nsummary = \"s.\"\nextra = 1\n",
        )
        .unwrap_err() else {
            panic!("expected a parse error");
        };
        assert!(source.to_string().contains("extra"), "{source}");
    }

    #[test]
    fn bundled_manifest_accepts_a_valid_manifest() {
        let manifest = bundled_manifest(MANIFEST);
        assert_eq!(manifest.id, "midori-ui");
    }

    #[test]
    #[should_panic(expected = "the bundled plugin manifest is valid")]
    fn bundled_manifest_panics_on_invalid_text() {
        bundled_manifest("id = \"p\"\n");
    }

    #[test]
    fn a_real_akivili_manifest_still_parses_as_far_as_its_form_allows() {
        // akivili's holographic plugin manifest: every shared field follows
        // the same rules, so the only thing midori cannot do with it is load
        // it — its form is akivili's `web.vue-module`.
        let akivili = r#"
schema = 1
id = "celestia-holographic"
version = "0.1.0"
provider = "official"
description = "Three-dimensional digital twin of the deployed hardware."
form = "web.vue-module"

[title_i18n]
"en" = "Twin (3D)"

[[resources]]
kind = "webui.page-type"
name = "shell"

[[agents]]
folder = "holographic"
name = "Holographic"
tools = ["bind_overlay", "move_camera", "place_model"]

[[agent_tools]]
agent = "holographic"
name = "move_camera"
description = "Operates the holographic plugin surface."
origin = "host"
schema = {}
"#;
        match PluginManifest::parse(akivili) {
            Err(ManifestError::Parse { source }) => {
                assert!(source.to_string().contains("web.vue-module"), "{source}");
            }
            other => panic!("expected the form to be refused, got {other:?}"),
        }
    }
}
