//! Draws a midori scene in a browser, on `wasm32-wasip2`, through the tairitsu
//! `webgl` interface.
//!
//! This crate is the half of midori that runs where Bevy does not. It reads the
//! same TOML a native scene does (`midori-scene`) and hands the result to the host through the
//! WIT interface tairitsu's browser glue implements. No `wasm-bindgen`, no
//! `web-sys`: the component model is the only thing between this code and the
//! canvas, which is what `tools/wasip2_closure.py` holds it to.
//!
//! What it draws in this first cut: one `model.gltf` (a single primitive, PBR
//! metallic-roughness, no textures), `light.directional`, `light.ambient`, a
//! perspective `camera`, and the position a `anim.track` / `anim.vector` puts a
//! node at. Skinning, morph targets, textures, shadows, environments and the
//! interface kinds are the next slices. `scene::frame` takes a `pose_of`
//! lookup, and `tracks::Tracks` answers it from the document's `anim.track` and
//! `anim.vector` nodes at the clock `boot` carries (the animation-frame
//! timestamp, with the first callback as its origin) — translation, rotation and
//! scale alike. `anim.rotation` (the quaternion-slerp kind), `anim.fsm` /
//! `state`, and the `Frame` clock are still unread.

#![deny(unsafe_code)]

pub mod asset;
#[cfg(target_family = "wasm")]
mod boot;
pub mod gl;
pub mod glsl;
pub mod gltf;
#[cfg(target_family = "wasm")]
pub mod host;
pub mod math;
pub mod scene;
pub mod tracks;

pub use gltf::{GlbError, Mesh};
pub use math::Mat4;
