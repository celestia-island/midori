//! `ui.node`: a flexbox container.

use bevy::color::Color;
use bevy::ui::prelude::*;
use midori_plugin::values::ColorSpec;
use midori_plugin::{MountCtx, MountError, RefreshCtx, Refreshed, SceneNode};
use serde::Deserialize;

use crate::geometry::{Dim, Inset};

/// Which layout algorithm arranges the node's children.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayMode {
    /// Flexbox.
    #[default]
    Flex,
    /// CSS Grid.
    Grid,
    /// Block layout.
    Block,
    /// The node takes no part in layout.
    None,
}

/// The main axis of a flex container.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Left to right.
    #[default]
    Row,
    /// Top to bottom.
    Column,
    /// Right to left.
    RowReverse,
    /// Bottom to top.
    ColumnReverse,
}

/// How children are aligned on the cross axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    /// The layout engine's own default.
    #[default]
    Default,
    /// Packed towards the start of the cross axis.
    Start,
    /// Centered on the cross axis.
    Center,
    /// Packed towards the end of the cross axis.
    End,
    /// Stretched across the cross axis.
    Stretch,
    /// Aligned on their baselines.
    Baseline,
}

/// How children are distributed on the main axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Justify {
    /// Packed towards the start of the main axis.
    #[default]
    Start,
    /// Centered on the main axis.
    Center,
    /// Packed towards the end of the main axis.
    End,
    /// Evenly spaced, flush with both ends.
    SpaceBetween,
    /// Evenly spaced with half-size gaps at both ends.
    SpaceAround,
    /// Evenly spaced with equal gaps everywhere.
    SpaceEvenly,
}

impl From<DisplayMode> for Display {
    fn from(mode: DisplayMode) -> Self {
        match mode {
            DisplayMode::Flex => Self::Flex,
            DisplayMode::Grid => Self::Grid,
            DisplayMode::Block => Self::Block,
            DisplayMode::None => Self::None,
        }
    }
}

impl From<Direction> for FlexDirection {
    fn from(direction: Direction) -> Self {
        match direction {
            Direction::Row => Self::Row,
            Direction::Column => Self::Column,
            Direction::RowReverse => Self::RowReverse,
            Direction::ColumnReverse => Self::ColumnReverse,
        }
    }
}

impl From<Align> for AlignItems {
    fn from(align: Align) -> Self {
        match align {
            Align::Default => Self::Default,
            Align::Start => Self::Start,
            Align::Center => Self::Center,
            Align::End => Self::End,
            Align::Stretch => Self::Stretch,
            Align::Baseline => Self::Baseline,
        }
    }
}

impl From<Justify> for JustifyContent {
    fn from(justify: Justify) -> Self {
        match justify {
            Justify::Start => Self::Start,
            Justify::Center => Self::Center,
            Justify::End => Self::End,
            Justify::SpaceBetween => Self::SpaceBetween,
            Justify::SpaceAround => Self::SpaceAround,
            Justify::SpaceEvenly => Self::SpaceEvenly,
        }
    }
}

/// The configuration of a `ui.node`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NodeConfig {
    /// Which layout algorithm arranges the children; flexbox by default.
    pub display: DisplayMode,
    /// The node's width.
    pub width: Dim,
    /// The node's height.
    pub height: Dim,
    /// A lower bound on the width.
    pub min_width: Dim,
    /// A lower bound on the height.
    pub min_height: Dim,
    /// An upper bound on the width.
    pub max_width: Dim,
    /// An upper bound on the height.
    pub max_height: Dim,
    /// Space between the node's edge and its contents.
    pub padding: Inset,
    /// Space around the node.
    pub margin: Inset,
    /// Space between children, on both axes.
    pub gap: Dim,
    /// The main axis of a flex container.
    pub direction: Direction,
    /// Whether children wrap onto a new line when they run out of room.
    pub wrap: bool,
    /// How eagerly the node takes extra space along the main axis.
    pub grow: f32,
    /// How children are aligned on the cross axis.
    pub align: Align,
    /// How children are distributed on the main axis.
    pub justify: Justify,
    /// The fill drawn behind the node's contents; none when absent.
    pub background: Option<ColorSpec>,
    /// The width of the border on all four sides.
    pub border_width: Dim,
    /// The color of the border.
    pub border_color: ColorSpec,
    /// The corner radius of the node.
    pub corner_radius: Dim,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            display: DisplayMode::Flex,
            width: Dim::Auto,
            height: Dim::Auto,
            min_width: Dim::Auto,
            min_height: Dim::Auto,
            max_width: Dim::Auto,
            max_height: Dim::Auto,
            padding: Inset::default(),
            margin: Inset::default(),
            gap: Dim::Px(0.0),
            direction: Direction::Row,
            wrap: false,
            grow: 0.0,
            align: Align::Default,
            justify: Justify::Start,
            background: None,
            border_width: Dim::Px(0.0),
            border_color: ColorSpec::WHITE,
            corner_radius: Dim::Px(0.0),
        }
    }
}

impl NodeConfig {
    /// The Bevy UI components the configuration renders as: the layout node,
    /// and the background and border colors when the configuration asks for
    /// them.
    pub fn to_parts(self) -> (Node, Option<BackgroundColor>, Option<BorderColor>) {
        let border = UiRect::all(self.border_width.into());
        let radius = match self.corner_radius {
            Dim::Px(radius) if radius <= 0.0 => BorderRadius::DEFAULT,
            // Spelled as `Val`: `BorderRadius::all` takes `impl Into<CornerRadius>`
            // and a bare `.into()` would leave the source type ambiguous.
            dim => BorderRadius::all(Val::from(dim)),
        };
        let node = Node {
            display: self.display.into(),
            width: self.width.into(),
            height: self.height.into(),
            min_width: self.min_width.into(),
            min_height: self.min_height.into(),
            max_width: self.max_width.into(),
            max_height: self.max_height.into(),
            padding: self.padding.into(),
            margin: self.margin.into(),
            row_gap: self.gap.into(),
            column_gap: self.gap.into(),
            flex_direction: self.direction.into(),
            flex_wrap: if self.wrap {
                FlexWrap::Wrap
            } else {
                FlexWrap::NoWrap
            },
            flex_grow: self.grow,
            align_items: self.align.into(),
            justify_content: self.justify.into(),
            border,
            border_radius: radius,
            ..Default::default()
        };
        let background = self
            .background
            .map(|color| BackgroundColor(Color::from(color)));
        let has_border = matches!(self.border_width, Dim::Px(width) if width > 0.0);
        let border_color = has_border.then(|| BorderColor::all(Color::from(self.border_color)));
        (node, background, border_color)
    }

    /// Mounts the node: adds the UI components to the node entity.
    pub fn mount(self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        if !(self.grow.is_finite() && self.grow >= 0.0) {
            return Err(MountError::config(
                node,
                "`grow` must be zero or a positive number",
            ));
        }
        let (layout, background, border_color) = self.to_parts();
        ctx.insert(layout);
        if let Some(background) = background {
            ctx.insert(background);
        }
        if let Some(border_color) = border_color {
            ctx.insert(border_color);
        }
        Ok(())
    }

    /// A container is layout and, when asked for, two colours, all of which
    /// are replaced where the node stands. What was put there before and is
    /// no longer asked for comes off: a background is drawn for as long as
    /// the component is on the node.
    pub fn refresh(
        self,
        node: &SceneNode,
        ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        if !(self.grow.is_finite() && self.grow >= 0.0) {
            return Err(MountError::config(
                node,
                "`grow` must be zero or a positive number",
            ));
        }
        let (layout, background, border_color) = self.to_parts();
        ctx.insert(layout);
        match background {
            Some(background) => {
                ctx.insert(background);
            }
            None => {
                ctx.remove::<BackgroundColor>();
            }
        }
        match border_color {
            Some(border_color) => {
                ctx.insert(border_color);
            }
            None => {
                ctx.remove::<BorderColor>();
            }
        }
        Ok(Refreshed::Applied)
    }
}
