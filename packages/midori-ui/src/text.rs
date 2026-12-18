//! `ui.text`: a single run of text.

use bevy::ecs::world::World;
use bevy::text::{FontSize, FontStyle, FontWeight, Justify, TextColor, TextFont, TextLayout};
use bevy::ui::prelude::Text;
use midori_plugin::values::ColorSpec;
use midori_plugin::{MountCtx, MountError, RefreshCtx, Refreshed, SceneNode};
use serde::Deserialize;

/// How heavy the glyphs are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weight {
    /// The font's regular weight.
    #[default]
    Normal,
    /// The font's bold weight.
    Bold,
}

/// How each line is aligned within the text's box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    /// Flush left.
    #[default]
    Left,
    /// Centered.
    Center,
    /// Flush right.
    Right,
}

/// The configuration of a `ui.text`. `text` is the only required key.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextConfig {
    /// What to draw.
    pub text: String,
    /// The font size in logical pixels.
    #[serde(default = "default_size")]
    pub size: f32,
    /// The color of the glyphs.
    #[serde(default)]
    pub color: ColorSpec,
    /// How heavy the glyphs are.
    #[serde(default)]
    pub weight: Weight,
    /// Whether the glyphs are slanted.
    #[serde(default)]
    pub italic: bool,
    /// How each line is aligned within the text's box.
    #[serde(default)]
    pub align: TextAlign,
    /// A font file, read from the scene's own directory:
    /// `font_file = "Inter.ttf"`.
    ///
    /// The only way to choose a font on purpose. A family name would mean
    /// asking the host which fonts it has, and two machines would then draw
    /// the same document differently; worse, a name the host does not know
    /// draws nothing at all, silently. A file travels with the scene, and a
    /// file that is missing is reported before a window opens.
    ///
    /// Worth knowing: the font compiled into the engine has no CJK glyphs, so
    /// a scene with Chinese, Japanese or Korean text must name a font file
    /// that has them.
    #[serde(default)]
    pub font_file: Option<String>,
}

fn default_size() -> f32 {
    20.0
}

impl TextConfig {
    /// Mounts the node: adds the text components to the node entity.
    /// What this configuration draws: a text node, its font, its colour and
    /// its line box. `world` is asked for the asset server, when the font
    /// comes from a file beside the scene.
    fn parts(
        self,
        node: &SceneNode,
        world: &mut World,
    ) -> Result<(Text, TextFont, TextColor, TextLayout), MountError> {
        if !(self.size.is_finite() && self.size > 0.0) {
            return Err(MountError::config(node, "`size` must be a positive number"));
        }
        let justify = match self.align {
            TextAlign::Left => Justify::Left,
            TextAlign::Center => Justify::Center,
            TextAlign::Right => Justify::Right,
        };
        // Where the glyphs come from: a file beside the scene, or the font
        // compiled into the engine.
        let font = match &self.font_file {
            None => bevy::text::FontSource::default(),
            Some(file) => {
                let resolved = (|world: &mut World| {
                    let root = world
                        .get_resource::<midori_plugin::SceneAssets>()
                        .map(|assets| assets.root.clone())
                        .unwrap_or_default();
                    let path = if std::path::Path::new(file).is_absolute() {
                        std::path::PathBuf::from(file)
                    } else {
                        root.join(file)
                    };
                    if !path.is_file() {
                        return Err(format!(
                            "`font_file` names `{}`, which is not a file",
                            path.display()
                        ));
                    }
                    // Relative to the asset root, which is the scene's own
                    // directory: the same rule the model plugin follows.
                    let named = if std::path::Path::new(file).is_absolute() {
                        path.to_string_lossy().into_owned()
                    } else {
                        file.clone()
                    };
                    Ok(world
                        .get_resource::<bevy::asset::AssetServer>()
                        .map(|server| {
                            bevy::text::FontSource::from(server.load::<bevy::text::Font>(named))
                        }))
                })(world);
                match resolved {
                    // The file is there and a world with no asset server has
                    // been given everything it can check.
                    Ok(None) => bevy::text::FontSource::default(),
                    Ok(Some(source)) => source,
                    Err(why) => return Err(MountError::config(node, why)),
                }
            }
        };
        Ok((
            Text::new(self.text),
            TextFont {
                font,
                font_size: FontSize::Px(self.size),
                weight: match self.weight {
                    Weight::Normal => FontWeight::NORMAL,
                    Weight::Bold => FontWeight::BOLD,
                },
                style: if self.italic {
                    FontStyle::Italic
                } else {
                    FontStyle::Normal
                },
                ..Default::default()
            },
            TextColor(self.color.into()),
            TextLayout::justify(justify),
        ))
    }

    /// Mounts the node: adds the text to the node entity.
    pub fn mount(self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        let parts = ctx.world_scope(|world| self.parts(node, world))?;
        ctx.insert(parts);
        Ok(())
    }

    /// Text is four components on the node, so a change to it is the same
    /// four components put back — the glyphs included, when the font changed.
    pub fn refresh(
        self,
        node: &SceneNode,
        ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        let parts = ctx.world_scope(|world| self.parts(node, world))?;
        ctx.insert(parts);
        Ok(Refreshed::Applied)
    }
}
