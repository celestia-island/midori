//! Lengths and insets as they are written in a scene, and how they map onto
//! Bevy UI's [`Val`] and [`UiRect`].
//!
//! A length is a number of logical pixels, or a string with a unit:
//! `"auto"`, `"12.5px"`, `"50%"`, `"10vw"`, `"10vh"`, `"10vmin"`, `"10vmax"`,
//! `"1.5em"` or `"2rem"`.
//!
//! An inset (padding, margin, border) is CSS shorthand:
//!
//! | written as            | meaning                                    |
//! |-----------------------|--------------------------------------------|
//! | `16`                  | all four sides                             |
//! | `[16, 24]`            | vertical `16`, horizontal `24`             |
//! | `[16, 24, 32, 48]`    | top, right, bottom, left                   |

use std::fmt;

use bevy::ui::prelude::{UiRect, Val};
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// A length along one axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub enum Dim {
    /// Let the layout decide.
    #[default]
    Auto,
    /// Logical pixels.
    Px(f32),
    /// A share of the parent.
    Percent(f32),
    /// A share of the viewport width.
    Vw(f32),
    /// A share of the viewport height.
    Vh(f32),
    /// A share of the smaller viewport edge.
    VMin(f32),
    /// A share of the larger viewport edge.
    VMax(f32),
    /// Multiples of the node's font size.
    Em(f32),
    /// Multiples of the root font size.
    Rem(f32),
}

impl From<Dim> for Val {
    fn from(dim: Dim) -> Self {
        match dim {
            Dim::Auto => Self::Auto,
            Dim::Px(v) => Self::Px(v),
            Dim::Percent(v) => Self::Percent(v),
            Dim::Vw(v) => Self::Vw(v),
            Dim::Vh(v) => Self::Vh(v),
            Dim::VMin(v) => Self::VMin(v),
            Dim::VMax(v) => Self::VMax(v),
            Dim::Em(v) => Self::Em(v),
            Dim::Rem(v) => Self::Rem(v),
        }
    }
}

impl Dim {
    /// `dim` as a number of pixels, when it is one.
    pub fn px(value: f32) -> Self {
        Self::Px(value)
    }

    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("auto") {
            return Some(Self::Auto);
        }
        let is_numeric = |c: char| c.is_ascii_digit() || c == '.' || c == '-' || c == '+';
        let split = text.find(|c: char| !is_numeric(c)).unwrap_or(text.len());
        let value: f32 = text[..split].trim().parse().ok()?;
        let unit = text[split..].trim().to_ascii_lowercase();
        let dim = match unit.as_str() {
            "" | "px" => Self::Px(value),
            "%" => Self::Percent(value),
            "vw" => Self::Vw(value),
            "vh" => Self::Vh(value),
            "vmin" => Self::VMin(value),
            "vmax" => Self::VMax(value),
            "em" => Self::Em(value),
            "rem" => Self::Rem(value),
            _ => return None,
        };
        dim.is_finite().then_some(dim)
    }

    fn is_finite(self) -> bool {
        match self {
            Self::Auto => true,
            Self::Px(v)
            | Self::Percent(v)
            | Self::Vw(v)
            | Self::Vh(v)
            | Self::VMin(v)
            | Self::VMax(v)
            | Self::Em(v)
            | Self::Rem(v) => v.is_finite(),
        }
    }
}

impl fmt::Display for Dim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::Px(v) => write!(f, "{v}px"),
            Self::Percent(v) => write!(f, "{v}%"),
            Self::Vw(v) => write!(f, "{v}vw"),
            Self::Vh(v) => write!(f, "{v}vh"),
            Self::VMin(v) => write!(f, "{v}vmin"),
            Self::VMax(v) => write!(f, "{v}vmax"),
            Self::Em(v) => write!(f, "{v}em"),
            Self::Rem(v) => write!(f, "{v}rem"),
        }
    }
}

struct DimVisitor;

impl Visitor<'_> for DimVisitor {
    type Value = Dim;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "a number of pixels, or a string such as `auto`, `12.5px`, `50%`, `10vw` or `1.5em`",
        )
    }

    fn visit_i64<E>(self, v: i64) -> Result<Dim, E>
    where
        E: serde::de::Error,
    {
        self.visit_f64(v as f64)
    }

    fn visit_u64<E>(self, v: u64) -> Result<Dim, E>
    where
        E: serde::de::Error,
    {
        self.visit_f64(v as f64)
    }

    fn visit_f64<E>(self, v: f64) -> Result<Dim, E>
    where
        E: serde::de::Error,
    {
        if v.is_finite() {
            Ok(Dim::Px(v as f32))
        } else {
            Err(E::custom("a length must be a finite number"))
        }
    }

    fn visit_str<E>(self, v: &str) -> Result<Dim, E>
    where
        E: serde::de::Error,
    {
        Dim::parse(v).ok_or_else(|| E::custom(format!("`{v}` is not a length")))
    }
}

impl<'de> Deserialize<'de> for Dim {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(DimVisitor)
    }
}

/// An inset on the four sides of a box. Absent means zero on every side, as
/// it does for a Bevy UI node.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Inset {
    /// Inset from the left edge.
    pub left: Dim,
    /// Inset from the right edge.
    pub right: Dim,
    /// Inset from the top edge.
    pub top: Dim,
    /// Inset from the bottom edge.
    pub bottom: Dim,
}

impl Default for Inset {
    fn default() -> Self {
        Self::all(Dim::Px(0.0))
    }
}

impl Inset {
    /// The same inset on every side.
    pub fn all(dim: Dim) -> Self {
        Self {
            left: dim,
            right: dim,
            top: dim,
            bottom: dim,
        }
    }
}

impl From<Inset> for UiRect {
    fn from(inset: Inset) -> Self {
        Self {
            left: inset.left.into(),
            right: inset.right.into(),
            top: inset.top.into(),
            bottom: inset.bottom.into(),
        }
    }
}

struct InsetVisitor;

impl<'de> Visitor<'de> for InsetVisitor {
    type Value = Inset;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "one length for all sides, `[vertical, horizontal]`, or `[top, right, bottom, left]`",
        )
    }

    fn visit_i64<E>(self, v: i64) -> Result<Inset, E>
    where
        E: serde::de::Error,
    {
        self.visit_f64(v as f64)
    }

    fn visit_u64<E>(self, v: u64) -> Result<Inset, E>
    where
        E: serde::de::Error,
    {
        self.visit_f64(v as f64)
    }

    fn visit_f64<E>(self, v: f64) -> Result<Inset, E>
    where
        E: serde::de::Error,
    {
        DimVisitor
            .visit_f64::<E>(v)
            .map(Inset::all)
            .map_err(|_| E::custom("an inset must be a finite number"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Inset, E>
    where
        E: serde::de::Error,
    {
        DimVisitor.visit_str::<E>(v).map(Inset::all)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Inset, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut sides = Vec::new();
        while let Some(dim) = seq.next_element::<Dim>()? {
            sides.push(dim);
        }
        let inset = match sides.as_slice() {
            [all] => Inset::all(*all),
            [vertical, horizontal] => Inset {
                left: *horizontal,
                right: *horizontal,
                top: *vertical,
                bottom: *vertical,
            },
            [top, right, bottom, left] => Inset {
                left: *left,
                right: *right,
                top: *top,
                bottom: *bottom,
            },
            other => {
                return Err(serde::de::Error::custom(format!(
                    "an inset takes 1, 2 or 4 lengths, not {}",
                    other.len()
                )));
            }
        };
        Ok(inset)
    }
}

impl<'de> Deserialize<'de> for Inset {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(InsetVisitor)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use serde::Deserialize;

    use super::*;

    #[test]
    fn lengths() {
        #[derive(Deserialize)]
        struct Wrap {
            length: Dim,
        }
        let cases = [
            ("length = 12", Dim::Px(12.0)),
            ("length = 12.5", Dim::Px(12.5)),
            ("length = \"12\"", Dim::Px(12.0)),
            ("length = \"auto\"", Dim::Auto),
            ("length = \"12.5px\"", Dim::Px(12.5)),
            ("length = \"50%\"", Dim::Percent(50.0)),
            ("length = \"10vw\"", Dim::Vw(10.0)),
            ("length = \"10VH\"", Dim::Vh(10.0)),
            ("length = \"1.5em\"", Dim::Em(1.5)),
            ("length = \"2rem\"", Dim::Rem(2.0)),
            ("length = \"3vmin\"", Dim::VMin(3.0)),
            ("length = \"3vmax\"", Dim::VMax(3.0)),
        ];
        for (text, expected) in cases {
            let wrap: Wrap = toml::from_str(text).unwrap();
            assert_eq!(wrap.length, expected, "{text}");
        }
        for bad in [
            "length = \"red\"",
            "length = \"12emx\"",
            "length = \"px\"",
            "length = nan",
        ] {
            assert!(
                toml::from_str::<Wrap>(bad).is_err(),
                "{bad} must be refused"
            );
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Defaults {
            length: Dim,
        }
        assert_eq!(toml::from_str::<Defaults>("").unwrap().length, Dim::Auto);
    }

    #[test]
    fn lengths_round_trip_through_display() {
        for dim in [
            Dim::Auto,
            Dim::Px(12.5),
            Dim::Percent(50.0),
            Dim::Vw(10.0),
            Dim::Vh(10.0),
            Dim::VMin(3.0),
            Dim::VMax(3.0),
            Dim::Em(1.5),
            Dim::Rem(2.0),
        ] {
            assert_eq!(Dim::parse(&dim.to_string()), Some(dim), "{dim}");
        }
    }

    #[test]
    fn lengths_map_onto_val() {
        assert_eq!(Val::from(Dim::Auto), Val::Auto);
        assert_eq!(Val::from(Dim::Px(4.0)), Val::Px(4.0));
        assert_eq!(Val::from(Dim::Percent(50.0)), Val::Percent(50.0));
    }

    #[test]
    fn insets_follow_css_shorthand() {
        #[derive(Deserialize)]
        struct Wrap {
            inset: Inset,
        }
        let all: Wrap = toml::from_str("inset = 16").unwrap();
        assert_eq!(all.inset, Inset::all(Dim::Px(16.0)));

        let text: Wrap = toml::from_str("inset = \"2em\"").unwrap();
        assert_eq!(text.inset, Inset::all(Dim::Em(2.0)));

        let pair: Wrap = toml::from_str("inset = [16, 24]").unwrap();
        assert_eq!(
            pair.inset,
            Inset {
                left: Dim::Px(24.0),
                right: Dim::Px(24.0),
                top: Dim::Px(16.0),
                bottom: Dim::Px(16.0),
            }
        );

        let quad: Wrap = toml::from_str("inset = [16, 24, 32, 48]").unwrap();
        assert_eq!(
            quad.inset,
            Inset {
                left: Dim::Px(48.0),
                right: Dim::Px(24.0),
                top: Dim::Px(16.0),
                bottom: Dim::Px(32.0),
            }
        );

        for bad in [
            "inset = []",
            "inset = [1, 2, 3]",
            "inset = [1, 2, 3, 4, 5]",
            "inset = \"nope\"",
        ] {
            assert!(
                toml::from_str::<Wrap>(bad).is_err(),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn insets_map_onto_uirect() {
        let rect = UiRect::from(Inset::all(Dim::Px(8.0)));
        assert_eq!(rect, UiRect::all(Val::Px(8.0)));
    }
}
