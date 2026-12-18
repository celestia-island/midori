//! Errors reported while mounting a scene.

use midori_scene::{SceneIssue, SceneNode};
use serde::de::DeserializeOwned;

/// Something that went wrong while mounting one scene node.
///
/// A mount error never aborts the scene: the engine records it, leaves the
/// node it concerns out of the world together with everything written under
/// it, and carries on with the siblings, so an author sees every problem in
/// one pass. When something was written under the node, the message says how
/// much of the document that takes with it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MountError {
    /// No registered plugin interprets the node's kind.
    #[error(
        "no plugin provides kind `{kind}` (available: {available}){}",
        unmounted_note(.unmounted)
    )]
    UnknownKind {
        /// The id of the node whose kind nobody provides.
        node_id: String,
        /// The unowned kind.
        kind: String,
        /// The kinds that *are* available, as a comma-separated list.
        available: String,
        /// How many nodes are written under this one; they are not mounted.
        unmounted: usize,
    },
    /// The owning plugin refused the node, almost always because of its
    /// configuration.
    #[error("{message}")]
    Node {
        /// The id of the refused node.
        node_id: String,
        /// The kind of the refused node.
        kind: String,
        /// What the plugin found wrong, in the plugin's own words.
        message: String,
    },
}

impl MountError {
    /// The id of the node the error concerns.
    pub fn node_id(&self) -> &str {
        match self {
            Self::UnknownKind { node_id, .. } | Self::Node { node_id, .. } => node_id,
        }
    }

    /// The kind of the node the error concerns.
    pub fn kind(&self) -> &str {
        match self {
            Self::UnknownKind { kind, .. } | Self::Node { kind, .. } => kind,
        }
    }

    /// Notes that `count` nodes are written under the refused node, and so
    /// were not mounted either. Nothing is added when there are none.
    pub fn with_unmounted_under(mut self, count: usize) -> Self {
        if count == 0 {
            return self;
        }
        let note = unmounted_note(&count);
        match &mut self {
            Self::UnknownKind { unmounted, .. } => *unmounted = count,
            Self::Node { message, .. } => {
                message.push_str(&note);
            }
        }
        self
    }

    /// Builds a [`MountError::Node`] for a plugin that refuses `node`.
    pub fn config(node: &SceneNode, message: impl Into<String>) -> Self {
        Self::Node {
            node_id: node.id.clone(),
            kind: node.kind.clone(),
            message: message.into(),
        }
    }

    /// Builds a [`MountError::Node`] out of a failed
    /// [`parse_config`](crate::parse_config), naming the key at fault.
    pub fn invalid_config(node: &SceneNode, source: &toml::de::Error) -> Self {
        Self::config(node, format!("invalid config: {source}"))
    }
}

impl From<MountError> for SceneIssue {
    fn from(error: MountError) -> Self {
        Self {
            node_id: Some(error.node_id().to_owned()),
            message: error.to_string(),
        }
    }
}

/// `; N node(s) under it were not mounted`, or nothing when `count` is zero.
fn unmounted_note(count: &usize) -> String {
    if *count == 0 {
        String::new()
    } else {
        format!("; {count} node(s) under it were not mounted")
    }
}

/// Deserializes a node's raw configuration into the plugin's own config type.
///
/// `T` normally derives `Deserialize` with `#[serde(deny_unknown_fields)]`, so
/// a mistyped key is reported by name instead of being silently defaulted.
pub fn parse_config<T>(node: &SceneNode) -> Result<T, MountError>
where
    T: DeserializeOwned,
{
    toml::Value::Table(node.config.clone())
        .try_into()
        .map_err(|source| MountError::invalid_config(node, &source))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use midori_scene::RawConfig;
    use serde::Deserialize;

    use super::*;

    fn node(config: RawConfig) -> SceneNode {
        SceneNode {
            id: "n".into(),
            kind: "demo.widget".into(),
            transform: None,
            config,
            children: Vec::new(),
        }
    }

    #[test]
    fn config_error_names_the_offending_key() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)] // only deserialized, never read
        struct Widget {
            label: String,
        }

        let node: SceneNode =
            toml::from_str("id = \"n\"\nkind = \"demo.widget\"\n[config]\nlabl = \"x\"\n").unwrap();
        let error = parse_config::<Widget>(&node).unwrap_err();
        assert_eq!(error.node_id(), "n");
        assert_eq!(error.kind(), "demo.widget");
        // The exact tail ("expected `label`" vs "expected one of `label`") is
        // serde's wording and varies with the number of fields; what matters
        // is that the mistyped key and the wanted key are both named.
        let message = error.to_string();
        assert!(
            message.starts_with("invalid config: unknown field `labl`")
                && message.contains("`label`"),
            "{message}"
        );
        match &error {
            MountError::Node { node_id, kind, .. } => {
                assert_eq!((node_id.as_str(), kind.as_str()), ("n", "demo.widget"));
            }
            other => panic!("expected Node, got {other:?}"),
        }
    }

    #[test]
    fn config_parses_from_an_absent_table() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields, default)]
        #[allow(dead_code)] // only deserialized to prove defaults apply
        struct Defaults {
            count: u32,
        }
        impl Default for Defaults {
            fn default() -> Self {
                Self { count: 7 }
            }
        }

        let parsed: Defaults = parse_config(&node(RawConfig::new())).unwrap();
        assert_eq!(parsed.count, 7);
    }

    #[test]
    fn a_refused_node_says_how_much_of_the_document_went_with_it() {
        let bare = MountError::config(&node(RawConfig::new()), "nope");
        assert_eq!(bare.clone().with_unmounted_under(0).to_string(), "nope");
        assert_eq!(
            bare.with_unmounted_under(3).to_string(),
            "nope; 3 node(s) under it were not mounted"
        );

        let unknown = MountError::UnknownKind {
            node_id: "n".into(),
            kind: "demo.missing".into(),
            available: "demo.widget".into(),
            unmounted: 0,
        };
        assert_eq!(
            unknown.to_string(),
            "no plugin provides kind `demo.missing` (available: demo.widget)"
        );
        assert_eq!(
            unknown.with_unmounted_under(2).to_string(),
            "no plugin provides kind `demo.missing` (available: demo.widget); \
             2 node(s) under it were not mounted"
        );
    }

    #[test]
    fn unknown_kind_lists_what_is_available() {
        let error = MountError::UnknownKind {
            node_id: "n".into(),
            kind: "demo.missing".into(),
            available: "demo.widget".into(),
            unmounted: 0,
        };
        assert_eq!(
            error.to_string(),
            "no plugin provides kind `demo.missing` (available: demo.widget)"
        );
    }
}
