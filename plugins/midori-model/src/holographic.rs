//! The holographic ghost: chest's scan-line surface as a Bevy material.
//!
//! The surface is [`HolographicMaterial`], a custom material drawn additively
//! (no depth write, see the shader's note). Its colours come from the accent,
//! read as linear, exactly as the board derives them (`createHolographicShaderMaterial`
//! in shittim-chest's `services/three/shaders.ts`):
//!
//! | uniform     | value                        |
//! |-------------|------------------------------|
//! | inner       | accent × 0.12                |
//! | edge        | accent                       |
//! | scan        | accent 40% toward white      |
//! | flow        | accent 70% toward white      |
//! | core alpha  | 0.05                         |
//! | edge alpha  | 0.85                         |
//! | scan        | strength 1.0, fresnel 2.5    |
//!
//! What moves it is the scene's clock, not the wall: [`HolographicMaterial::seconds`]
//! is where the ghost stands in time, and the plugin's `advance_ghosts` system
//! sets it from [`SceneClock`](midori_plugin::SceneClock) — so a still at `--at 2`
//! is the picture of second two, and two runs of the same scene agree byte for
//! byte.

use bevy::asset::{Asset, Handle};
use bevy::color::{LinearRgba, Mix};
use bevy::material::AlphaMode;
use bevy::pbr::Material;
use bevy::reflect::TypePath;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::{Shader, ShaderRef};

use crate::Dressed;

/// The holographic shader, compiled into the plugin.
pub fn holo_shader() -> Shader {
    Shader::from_wesl(include_str!("../holographic.wesl"), file!())
}

/// The holographic shader's handle. A material names its shader by a static
/// handle, so it has to be this fixed one and not one an asset server hands out.
pub const HOLO_SHADER_HANDLE: Handle<Shader> =
    bevy::asset::uuid_handle!("6f1c0d7e-4a3b-4c2e-9d1f-0a5b8c7e2f41");

/// The accent's share of white in the slow scan band.
const SCAN_TOWARD_WHITE: f32 = 0.4;
/// The accent's share of white in the fast flow pulse.
const FLOW_TOWARD_WHITE: f32 = 0.7;
/// How much of the accent the model's faces show.
const INNER_SCALE: f32 = 0.12;
/// The rim falloff: higher is a thinner rim.
const FRESNEL_POWER: f32 = 2.5;

/// The material's binding. The two `vec4`s of scalars are that shape because
/// a uniform's members are 16 bytes apart.
#[derive(Clone, Copy, ShaderType, Debug, PartialEq)]
struct GhostUniform {
    inner_color: LinearRgba,
    edge_color: LinearRgba,
    scan_color: LinearRgba,
    flow_color: LinearRgba,
    /// (time in seconds, core alpha, edge alpha, scan strength)
    params: bevy::math::Vec4,
    /// (fresnel power, 0, 0, 0)
    fresnel: bevy::math::Vec4,
}

/// A model drawn as an additive ghost with animated scan lines.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct HolographicMaterial {
    #[uniform(0)]
    settings: GhostUniform,
    /// The clock rate: the ghost's time is the scene's time times this.
    time_scale: f32,
    /// Where the ghost stands in scene time, before its own rate applies.
    seconds: f32,
}

impl HolographicMaterial {
    /// The ghost for a dressed role: its accent and its clock rate.
    pub fn new(dressed: Dressed) -> Self {
        let accent = dressed.accent();
        let white = LinearRgba::new(1.0, 1.0, 1.0, 1.0);
        Self {
            settings: GhostUniform {
                inner_color: accent * INNER_SCALE,
                edge_color: accent,
                scan_color: accent.mix(&white, SCAN_TOWARD_WHITE),
                flow_color: accent.mix(&white, FLOW_TOWARD_WHITE),
                params: bevy::math::Vec4::new(0.0, 0.05, 0.85, 1.0),
                fresnel: bevy::math::Vec4::new(FRESNEL_POWER, 0.0, 0.0, 0.0),
            },
            time_scale: dressed.time_scale(),
            seconds: 0.0,
        }
    }

    /// Where the ghost stands in scene time.
    pub fn seconds(&self) -> f32 {
        self.seconds
    }

    /// The accent scaled down: what the model's faces show.
    pub fn inner_color(&self) -> LinearRgba {
        self.settings.inner_color
    }

    /// The colour of the slow scan band.
    pub fn scan_color(&self) -> LinearRgba {
        self.settings.scan_color
    }

    /// The colour of the fast flow pulse.
    pub fn flow_color(&self) -> LinearRgba {
        self.settings.flow_color
    }

    /// The rim falloff exponent.
    pub fn fresnel_power(&self) -> f32 {
        self.settings.fresnel.x
    }

    /// The accent on the rim, as the shader reads it.
    pub fn edge_color(&self) -> LinearRgba {
        self.settings.edge_color
    }

    /// The shader's scalars: (time, core alpha, edge alpha, scan strength).
    pub fn parameters(&self) -> bevy::math::Vec4 {
        self.settings.params
    }

    /// The time the shader is shown: the scene's time at the material's rate.
    pub fn shown_time(&self) -> f32 {
        self.settings.params.x
    }

    /// Moves the ghost to `seconds` of scene time.
    pub fn set_seconds(&mut self, seconds: f32) {
        self.seconds = seconds;
        self.settings.params.x = seconds * self.time_scale;
    }
}

impl Material for HolographicMaterial {
    fn fragment_shader() -> ShaderRef {
        HOLO_SHADER_HANDLE.clone().into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Add
    }

    fn enable_prepass() -> bool {
        // Nothing opaque to write into a depth or normal prepass.
        false
    }

    fn enable_shadows() -> bool {
        // Light passes through a ghost; it casts no shadow (the board draws
        // this role with `castShadow` off, as it does every shell).
        false
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use crate::Surface;

    /// The accent is taken as linear, and every colour the shader reads is
    /// derived from it the way the board derives its uniforms.
    #[test]
    fn the_uniforms_are_the_boards_derivations_of_the_accent() {
        // `#4091ff`: the theme's `64 145 255`, which the board hands to three.js
        // as the linear triple (0.251, 0.569, 1.0).
        let accent = LinearRgba::new(64.0 / 255.0, 145.0 / 255.0, 1.0, 1.0);
        let material = HolographicMaterial::new(Dressed::new(Surface::Holographic, accent, 1.0));

        assert_eq!(material.inner_color(), accent * INNER_SCALE);
        assert_eq!(material.settings.edge_color, accent);
        let scan = material.scan_color();
        assert!((scan.red - (accent.red + (1.0 - accent.red) * 0.4)).abs() < 1e-6);
        let flow = material.flow_color();
        assert!((flow.green - (accent.green + (1.0 - accent.green) * 0.7)).abs() < 1e-6);
        let params = material.parameters();
        assert_eq!((params.y, params.z, params.w), (0.05, 0.85, 1.0));
        assert_eq!(material.fresnel_power(), 2.5);
    }

    /// The ghost's time is the scene's time times its rate, and a rate of
    /// zero freezes it.
    #[test]
    fn the_ghost_keeps_the_scene_time_at_its_own_rate() {
        let accent = LinearRgba::new(0.2, 0.5, 1.0, 1.0);
        let mut material =
            HolographicMaterial::new(Dressed::new(Surface::Holographic, accent, 1.0));
        assert_eq!(material.seconds(), 0.0);
        material.set_seconds(2.0);
        assert_eq!((material.seconds(), material.shown_time()), (2.0, 2.0));

        let mut slow = HolographicMaterial::new(Dressed::new(Surface::Holographic, accent, 0.25));
        slow.set_seconds(2.0);
        assert_eq!((slow.seconds(), slow.shown_time()), (2.0, 0.5));

        let mut still = HolographicMaterial::new(Dressed::new(Surface::Holographic, accent, 0.0));
        still.set_seconds(30.0);
        assert_eq!(still.shown_time(), 0.0, "a rate of zero is a frozen ghost");
    }

    /// The material is additive and writes nothing into a prepass or a shadow map.
    #[test]
    fn the_ghost_is_additive_and_casts_nothing() {
        let material = HolographicMaterial::new(Dressed::new(
            Surface::Holographic,
            LinearRgba::new(0.2, 0.5, 1.0, 1.0),
            1.0,
        ));
        assert!(matches!(material.alpha_mode(), AlphaMode::Add));
        assert!(!HolographicMaterial::enable_prepass());
        assert!(!HolographicMaterial::enable_shadows());
        assert!(matches!(
            HolographicMaterial::fragment_shader(),
            ShaderRef::Handle(handle) if handle == HOLO_SHADER_HANDLE
        ));
    }
}
