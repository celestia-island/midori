//! Draws a midori scene in a browser, on `wasm32-wasip2`, through the tairitsu
//! `webgl` interface.
//!
//! This crate is the half of midori that runs where Bevy does not. It reads the
//! same TOML a native scene does (`midori-scene`) and hands the result to the host through the
//! WIT interface tairitsu's browser glue implements. No `wasm-bindgen`, no
//! `web-sys`: the component model is the only thing between this code and the
//! canvas, which is what `tools/wasip2_closure.py` holds it to.
//!
//! What it draws in this cut: one `model.gltf` (a single primitive, PBR
//! metallic-roughness with the material's base-colour PNG, JPEG, WebP or AVIF
//! decoded to RGBA8 and sampled at `TEXCOORD_0` through an `SRGB8_ALPHA8`
//! texture so the
//! texels arrive linear, multiplied by the material's linear `baseColorFactor`
//! when the file names a texture or factor — a material-less file keeps the
//! document's `color`; its `metallicRoughnessTexture` (linear: G roughness, B
//! metallic) times `metallicFactor`/`roughnessFactor` — a material that names
//! neither keeps the document's `metallic`/`roughness`; its linear
//! `normalTexture` with `scale`, rotated into world space by a TBN frame from
//! screen-space derivatives; its linear `occlusionTexture` (R) with `strength`
//! on the ambient term; and its sRGB `emissiveTexture` with `emissiveFactor` —
//! up to four morph targets with their POSITION
//! deltas applied and their NORMAL deltas read but not applied, and a skin of at
//! most `gltf::MAX_JOINTS` joints whose four-slot vertex weights the vertex
//! stage applies), `light.directional`, `light.ambient`, a perspective
//! `camera`, and the position, rotation and scale an `anim.track` /
//! `anim.vector` puts a node at. An image written as a relative `uri` is a file
//! beside the glb: the model records the slot and the path
//! (`gltf::Model::external_images`), `load` fetches each one through the same
//! `ResourceContext` as the scene and the glb, and
//! `gltf::install_external_images` decodes it into its slot before the mesh is
//! uploaded. An image written as a `data:` URI (RFC 2397, base64) has its bytes
//! in the glb's own JSON, so the reader decodes it at parse time and the chain
//! fetches nothing for it. Shadows, environments and the interface kinds are the
//! next slices; a KTX2 image is refused by name (a `.ktx2` in glTF is Basis
//! Universal, whose ETC1S/UASTC transcoder is not in this component's wasm
//! footprint), as is an image `mimeType` no decoder here reads. AVIF is
//! decoded: AV1 needs a decoder, and this component carries a pure-Rust one
//! (`avif-rust`), not a C/C++ dav1d/libaom;
//! a textureless model binds a 1×1 white texture so the one program's sampler
//! has no branch. `scene::frame` takes a `pose_of`, a `morph_of`, a
//! `joints_of` and a `model_of` lookup: `tracks::Tracks` answers the first from
//! the document's `anim.track`, `anim.vector` and `anim.rotation` nodes,
//! `morph::Morphs` the second from its `anim.morph` nodes, and `skin::Skinning`
//! the third from the glb's own skin, at the clock `boot` carries (the
//! animation-frame timestamp, with the first callback as its origin) —
//! translation, rotation and scale alike, `anim.rotation` (the quaternion-slerp
//! kind) through the same lookup, replacing the Euler orientation whole, and the
//! morph weights by the glb's own target names; a track written with
//! `clock = "frame"` reads the number of the frame being drawn instead of the
//! seconds, and a track with a `state` plays in the share the document's
//! `anim.fsm` gives that state, so a switch between two states is a cross-fade.
//! A joint is posed by the track whose target is the joint's glTF node name
//! (`Tracks::pose_at_joint`) and, when the document's `model.gltf` names one
//! with `animation = "<clip>"`, by the glb's own clip: `clip::Playback` reads
//! the file's `animations[]` and samples the named clip at the scene clock — the
//! clip's parts win over a track's, an uncovered part keeps the track's answer,
//! and a joint neither names keeps the file's bind pose. A clip does not loop
//! (native's paused player holds the last key) and a name the file does not
//! carry plays nothing (native's lookup `continue`s): both in `clip`'s docs.
//! A clip's samplers read LINEAR, STEP and CUBICSPLINE — `clip` carries the
//! specification's Hermite polynomial and its normalization rule for a rotation
//! — and a `weights` channel answers the mesh's whole morph-weight array, which
//! replaces the document's `anim.morph` answer whole. A clip may also drive
//! nodes that are not joints: for an unskinned mesh `clip::model_matrix`
//! composes the drawing node's world transform over the file's node tree and
//! `scene::frame` multiplies it after the document's own pose (`model_of`); a
//! skinned mesh ignores its drawing node's transform, as glTF says, and its
//! palette composes the clip over the whole tree.
//!
//! Every dynamically loaded resource — the scene's TOML text, the glb bytes the
//! document names and the external images an `images[].uri` names — comes
//! through `resource::ResourceContext`: the fetch is an injected hook (the
//! library opens no socket itself), beside hooks that rewrite a URL (a mirror),
//! answer from a local copy, transform fetched bytes (decrypt) and cache what
//! came back. `load` is the chain that drives them (scene, then glb, then each
//! image, in that order; the module documents why the images are sequential).
//! One context serves the boot and the page (`resource::shared`, made on
//! first use — a hook may arrive before `lifecycle.start`), and the three
//! page-side hooks drive it through `install_rewrite` / `install_provide` /
//! `install_clear`. The shared context is also what the exported
//! `resource-hooks` interface writes: tairitsu-web's
//! `consumer-resource-hooks` feature forwards the world's three exports to the
//! C symbols this crate defines in `boot` (the same seam shape as
//! `tairitsu_component_bootstrap`), and the wasm link resolves their
//! references against those definitions. The module's docs hold the order, the
//! consumer contract and the library-lane ordering
//! (`loadComponent → component.resourceHooks.* → call("start")`).

#![deny(unsafe_code)]

pub mod asset;
#[cfg(target_family = "wasm")]
mod boot;
pub mod clip;
pub mod gl;
pub mod glsl;
pub mod gltf;
#[cfg(target_family = "wasm")]
pub mod host;
pub mod load;
pub mod math;
pub mod morph;
pub mod resource;
pub mod scene;
pub mod skin;
pub mod tracks;

pub use gltf::{GlbError, Mesh};
pub use math::Mat4;
