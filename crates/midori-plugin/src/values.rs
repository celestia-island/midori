//! Shared vocabulary for scene configuration values.
//!
//! These are the value shapes every plugin config agrees on, so a scene author
//! writes a color or a length the same way wherever it appears.

use bevy::color::{Color, HexColorError, Srgba};
use serde::{Deserialize, Deserializer};

/// A color written as a CSS-style hex string: `#1f2937`, `1f2937`, `#fff`, or
/// `1f293780` with alpha.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorSpec(Color);

impl ColorSpec {
    /// Pure white — spelled the way `#ffffff` parses, so the default and
    /// the written form compare equal. (`Color::WHITE` is the *linear* white,
    /// which is the same color in another representation.)
    pub const WHITE: Self = Self(Color::srgb(1.0, 1.0, 1.0));

    /// Wraps an existing color.
    pub const fn new(color: Color) -> Self {
        Self(color)
    }

    /// The wrapped color.
    pub const fn color(self) -> Color {
        self.0
    }

    /// Parses a color exactly as a scene document writes it — in a node's
    /// `config` or in the window spec alike — so the two accept the same text.
    pub fn parse(text: &str) -> Result<Self, HexColorError> {
        Srgba::hex(text.trim()).map(|srgba| Self::new(srgba.into()))
    }
}

impl Default for ColorSpec {
    fn default() -> Self {
        Self::WHITE
    }
}

impl From<Color> for ColorSpec {
    fn from(color: Color) -> Self {
        Self(color)
    }
}

impl From<ColorSpec> for Color {
    fn from(spec: ColorSpec) -> Self {
        spec.color()
    }
}

impl<'de> Deserialize<'de> for ColorSpec {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(|source| {
            serde::de::Error::custom(format!(
                "`{text}` is not a CSS-style hex color such as `#1f2937` or `1f293780`: {source}"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use serde::Deserialize;

    use super::*;

    #[test]
    fn accepts_the_css_hex_shapes() {
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)] // only deserialized, never read
        struct Wrap {
            color: ColorSpec,
        }
        for text in [
            "color = \"#1f2937\"",
            "color = \"1f2937\"",
            "color = \"#fff\"",
            "color = \"ff00ff7f\"",
            "color = \" #FFFFFF \"",
        ] {
            let wrap: Wrap = toml::from_str(text).unwrap();
            let _ = wrap.color.color();
        }
        let white: ColorSpec = toml::from_str("color = \"#FFFFFF\"")
            .map(|w: Wrap| w.color)
            .unwrap();
        assert_eq!(white, ColorSpec::WHITE);
    }

    #[test]
    fn refuses_what_is_not_a_hex_color() {
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)] // only deserialized, never read
        struct Wrap {
            color: ColorSpec,
        }
        let error = toml::from_str::<Wrap>("color = \"red\"").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`red` is not a CSS-style hex color"),
            "{error}"
        );
        assert!(toml::from_str::<Wrap>("color = \"#12345\"").is_err());
    }

    #[test]
    fn parse_is_what_deserialization_does() {
        #[derive(Debug, Deserialize)]
        struct Wrap {
            color: ColorSpec,
        }

        // The window spec is parsed by hand, a node's config by serde; both
        // must accept exactly the same text.
        for text in ["#1f2937", " 1f2937 ", "#fff", "ff00ff7f"] {
            let by_hand = ColorSpec::parse(text).unwrap();
            let wrap: Wrap = toml::from_str(&format!("color = '{text}'")).unwrap();
            assert_eq!(by_hand, wrap.color, "{text:?}");
        }
        assert!(ColorSpec::parse("red").is_err());
        assert!(ColorSpec::parse("#12345").is_err());
        // What serde refuses, parse refuses, for the same reason.
        assert_eq!(
            ColorSpec::parse("#GGG").unwrap_err().to_string(),
            Srgba::hex("#GGG").unwrap_err().to_string()
        );
    }

    #[test]
    fn defaults_to_white() {
        #[derive(Debug, Deserialize, Default)]
        #[serde(default)]
        struct Wrap {
            color: ColorSpec,
        }
        assert_eq!(
            toml::from_str::<Wrap>("").unwrap().color,
            ColorSpec::default()
        );
    }
}
