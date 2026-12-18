// Unlit textured material, OPAQUE only: base_color.rgb × texture.rgb, alpha 1.
//
// This reproduces what StandardMaterial does to an unlit fragment for the
// one configuration where nothing else touches the pixel. Four kinds of
// work are told apart:
//
//   * Lighting, including `emissive`: `apply_pbr_lighting` is never called
//     on the unlit path (pbr_fragment.wesl), so emissive, metallic, normal
//     map, clearcoat, anisotropy and texture overrides reach no unlit
//     fragment. They need no clause and may not be given one — a clause
//     would wrongly refuse correct conversions.
//   * Runs *around* the unlit branch and does touch the pixel:
//       - parallax displaces the sampled UV before that branch
//         (`parallaxed_uv`) — refused by `from_standard` when `depth_map`
//         is set, because this shader samples `in.uv` raw;
//       - lightmap is sampled after it, driven by the mesh's `Lightmap`
//         component, not the material — the caller refuses the whole
//         conversion while any mesh carries one.
//   * Pipeline state the material selects: back-face culling. This
//     material's meshes are always culled `Some(Face::Back)`; a
//     StandardMaterial whose `cull_mode` is None (both sides) or
//     Some(Face::Front) (a negatively scaled glTF node) would draw
//     triangles this one culls — refused by `from_standard`. `double_sided`
//     is only one source of that state and does not itself change culling.
//   * The unlit fragment's own work, either reproduced here or refused:
//       - alpha: `AlphaMode::Opaque` overrides alpha to 1.0 (alpha_discard
//         in pbr_functions.wesl), which is what this fragment writes; Mask /
//         Blend / Add / Multiply need the discard or premultiply only the
//         PBR shader performs, so they are never converted;
//       - fog: applied only under a camera `DistanceFog` (compile-time
//         `@if`); the caller refuses while any camera carries one;
//       - UV: sampled on channel 0 with no transform; anything else refused;
//       - depth_bias: a render-pass depth bias this material cannot carry.
//
// The camera's output stage, not this shader, performs display encoding and
// tone mapping.

import bevy_pbr::render::forward_io::{FragmentOutput, VertexOutput};
import bevy_pbr::render::mesh_view_bindings::{fog, lights, view};
// The sun's shadow, straight from bevy_pbr: `shadows.wesl`'s directional
// path reads only the view binding and the shadow atlas, so it imports into
// this material as-is. (The point and spot paths in that module read the
// cluster storage buffers the lit modes lack; those lamps still refuse.)
import bevy_pbr::render::shadows::fetch_directional_shadow as bevy_shadow;
import bevy_pbr::render::shadows::fetch_point_shadow as bevy_point_shadow;
import bevy_pbr::render::shadows::fetch_spot_shadow as bevy_spot_shadow;
import bevy_pbr::render::mesh_view_bindings::clustered_lights;
@if(TONEMAP_IN_SHADER) import bevy_core_pipeline::tonemapping::tone_mapping;
import bevy_pbr::render::mesh_view_types::{FOG_MODE_EXPONENTIAL_SQUARED, FOG_MODE_LINEAR};
import bevy_render::maths::PI;
// POINT_LIGHT_FLAGS_SHADOWS_ENABLED_BIT in bevy_pbr's mesh_view_types; spots share it.
const PLACED_SHADOWS_ENABLED_BIT: u32 = 1u << 0u;

/// The uniform block of `BasicMaterial`; see `BasicUniform` in `basic.rs`.
struct BasicUniform {
    base_color: vec4<f32>,
    /// 0 = unlit, 1 = Lambert.
    mode: u32,
    /// Added after shading: three.js Lambert ends with `direct + indirect +
    /// emissive`, so this is not divided by pi and not multiplied by N·L.
    emissive: vec4<f32>,
    /// `MeshPhongMaterial.specular`; only the rgb is read.
    specular: vec4<f32>,
    /// `MeshPhongMaterial.shininess`.
    shininess: f32,
    // The scene's hemisphere light, if any (w of hemi_dir says which). Last,
    // because the Rust struct lists them last: field order IS the wire layout,
    // and a copy that put them after base_color read 187 at every tilt.
    hemi_sky: vec4<f32>,
    hemi_ground: vec4<f32>,
    hemi_dir: vec4<f32>,
    // The camera's headlight (rgb = colour x intensity, w = present).
    headlight: vec4<f32>,
    // Up to four clipping planes in three.js's shape: each row's xyz the
    // world-space normal, w the constant; a fragment on a plane's negative
    // side is discarded, combined by `clip_intersection` (every plane cuts /
    // any plane cuts). A zero first normal is no plane at all.
    clips: array<vec4<f32>, 4>,
    // How many of `clips` are real (0..=4).
    n_clips: f32,
    // three.js `material.clipIntersection`: 1 cuts only where every plane
    // cuts, 0 where any does.
    clip_intersection: f32,
    // Whether the document named a lit mode (or a mirror) for this mesh's
    // node: the vertex-colour member of Bevy's shared vertex interface turns
    // on under the flag, so a mesh the document marked shows its COLOR_0.
    vertex_colored: f32,
    // The scene's placed lamps, four vec4 each (see `BasicUniform`).
    n_placed: f32,
    placed: array<vec4<f32>, 64>,
    /// three.js's `alphaTest`: alpha below this discards the fragment. The
    /// conversion constructors fill it from the material's `Mask` alpha mode
    /// (glTF MASK); 0.0 means no test.
    alpha_test: f32,
};

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> material: BasicUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(1)
var base_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2)
var base_sampler: sampler;

// three.js `bsdfs.glsl.js`, r185, transcribed rather than approximated.
// `G_BlinnPhong_Implicit` is the constant 0.25; `D_BlinnPhong` is
// RECIPROCAL_PI * (shininess * 0.5 + 1.0) * pow(dotNH, shininess); `F_Schlick`
// is F0 + (f90 - F0) * pow(1 - dotVH, 5) with f90 = 1.
fn brdf_blinn_phong(
    light_dir: vec3<f32>,
    view_dir: vec3<f32>,
    normal: vec3<f32>,
    specular_color: vec3<f32>,
    shininess: f32,
) -> vec3<f32> {
    let half_dir = normalize(light_dir + view_dir);
    let dot_nh = clamp(dot(normal, half_dir), 0.0, 1.0);
    let dot_vh = clamp(dot(view_dir, half_dir), 0.0, 1.0);
    let f = specular_color + (vec3<f32>(1.0) - specular_color) * pow(1.0 - dot_vh, 5.0);
    let g = 0.25;
    let d = (1.0 / PI) * (shininess * 0.5 + 1.0) * pow(dot_nh, shininess);
    return f * (g * d);
}

// three.js's fog (`fog_fragment.glsl.js`), read off Bevy's fog uniform so the
// document's one `[camera.fog]` serves both the PBR path (Bevy's own ramp) and
// the lit modes (three.js's). Two things make this a recomputation rather than
// a reuse of Bevy's fog:
//
//   1. three.js measures the view-space distance along the camera axis
//      (`vFogDepth = -mvPosition.z`), not the Euclidean distance Bevy measures,
//      and its linear factor is a smoothstep, not Bevy's ramp.
//   2. `fog_fragment` comes AFTER `colorspace_fragment` in three.js's shader
//      chain, and `fogColor` is converted to the output colour space
//      (`WebGLMaterials.js`): the mix happens in sRGB, on the encoded colour.
//      Measured: a 188-grey plane under Fog(black, 2, 6) at depths 2..6 reads
//      188, 158, 94, 29, 0 — 188 x (1 - smoothstep) exactly, in sRGB. Mixing
//      in linear light read 187, 165, 110, 79: the same factor, wrong space.
//
// So: encode, mix, decode — and Bevy's own output encoding then lands on the
// intended sRGB value. The transfer functions are three.js's
// (`sRGBTransferOETF` / `sRGBTransferEOTF`, with its 0.41666 exponent).
fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return mix(pow(c, vec3<f32>(0.41666)) * 1.055 - vec3<f32>(0.055), c * 12.92,
        vec3<f32>(c <= vec3<f32>(0.0031308)));
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return mix(pow((c + vec3<f32>(0.055)) * (1.0 / 1.055), vec3<f32>(2.4)), c / 12.92,
        vec3<f32>(c <= vec3<f32>(0.04045)));
}

// The fog binding exists only on a view that HAS fog: Bevy declares binding 13
// under `@if(DISTANCE_FOG)` and `MeshPipeline::specialize` sets that def per
// view. Reading it on a view without one is a layout mismatch — the first
// version did, and every Lambert material on every un-fogged scene drew
// nothing (ten lanes black). So the function is gated the same way, with a
// no-op twin for un-fogged views.
@if(DISTANCE_FOG)
fn three_js_fog(rgb: vec3<f32>, world: vec3<f32>) -> vec3<f32> {
    let depth = -(view.view_from_world * vec4<f32>(world, 1.0)).z;
    var factor: f32;
    if (fog.mode == FOG_MODE_LINEAR) {
        factor = smoothstep(fog.be.x, fog.be.y, depth);
    } else if (fog.mode == FOG_MODE_EXPONENTIAL_SQUARED) {
        factor = 1.0 - exp(-fog.be.x * fog.be.x * depth * depth);
    } else {
        // Bevy's plain exponential has no three.js spelling; keep Bevy's.
        factor = 1.0 - exp(-fog.be.x * depth);
    }
    return srgb_to_linear(mix(linear_to_srgb(rgb), linear_to_srgb(fog.base_color.rgb), factor));
}
@else
fn three_js_fog(rgb: vec3<f32>, world: vec3<f32>) -> vec3<f32> {
    return rgb;
}

// three.js's point and spot lamps, attenuated as `lights_pars_begin.glsl.js`
// does: Frostbite's distance window over `decay`, a smooth cutoff at
// `distance`, and for a spot `smoothstep(coneCos, penumbraCos, angleCos)` with
// the direction measured from target toward the lamp. Returns the irradiance
// before N·L — the caller folds it in beside the directional sum.
// A placed lamp's shadow, through Bevy's own lookups (round 56). The lit
// modes bake the scene's lamps in their own order (`material.placed`), while
// Bevy's shadow lookups index its cluster objects; so the lamp is found in
// `clustered_lights.data` by its position (n and m are at most 16), and its
// shadow is read only when the lamp casts — a non-casting lamp has no depth
// texture bound, and reading one would darken everything. three.js's point
// and spot shadows are the same cubemap / spot-projection lookups.
fn placed_shadow(p: vec4<f32>, is_spot: bool, n: vec3<f32>, world: vec3<f32>, frag_coord: vec2<f32>) -> f32 {
    let total = min(arrayLength(&clustered_lights.data), 204u);
    for (var j: u32 = 0u; j < total; j = j + 1u) {
        let light = &clustered_lights.data[j];
        if (all(abs(light.position_radius.xyz - p.xyz) < vec3<f32>(1e-3))) {
            if ((light.flags & PLACED_SHADOWS_ENABLED_BIT) == 0u) {
                return 1.0;
            }
            let world4 = vec4<f32>(world, 1.0);
            if (is_spot) {
                return bevy_spot_shadow(j, world4, n, light.shadow_map_near_z, frag_coord);
            }
            return bevy_point_shadow(j, world4, n, frag_coord);
        }
    }
    return 1.0;
}

fn placed_irradiance(n: vec3<f32>, world: vec3<f32>, frag_coord: vec2<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    let count = u32(material.n_placed + 0.5);
    for (var i: u32 = 0u; i < count; i = i + 1u) {
        let p = material.placed[i * 4u];
        let c = material.placed[i * 4u + 1u];
        let s = material.placed[i * 4u + 2u];
        let k = material.placed[i * 4u + 3u];
        let to_light = p.xyz - world;
        let distance = length(to_light);
        let l = to_light / max(distance, 1e-6);
        var attenuation = 1.0 / max(pow(distance, c.w), 0.01);
        if (p.w > 0.0) {
            attenuation *= pow(saturate(1.0 - pow(distance / p.w, 4.0)), 2.0);
        }
        if (s.w > 0.5) {
            attenuation *= smoothstep(k.x, k.y, dot(l, s.xyz));
        }
        let shadow = placed_shadow(p, s.w > 0.5, n, world, frag_coord);
        sum += c.rgb * attenuation * shadow * clamp(dot(n, l), 0.0, 1.0);
    }
    return sum;
}

// The same lamps' contribution to the Phong highlight: each lamp's irradiance
// times the Blinn-Phong lobe toward that lamp.
fn placed_specular(v: vec3<f32>, n: vec3<f32>, world: vec3<f32>, frag_coord: vec2<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    let count = u32(material.n_placed + 0.5);
    for (var i: u32 = 0u; i < count; i = i + 1u) {
        let p = material.placed[i * 4u];
        let c = material.placed[i * 4u + 1u];
        let s = material.placed[i * 4u + 2u];
        let k = material.placed[i * 4u + 3u];
        let to_light = p.xyz - world;
        let distance = length(to_light);
        let l = to_light / max(distance, 1e-6);
        var attenuation = 1.0 / max(pow(distance, c.w), 0.01);
        if (p.w > 0.0) {
            attenuation *= pow(saturate(1.0 - pow(distance / p.w, 4.0)), 2.0);
        }
        if (s.w > 0.5) {
            attenuation *= smoothstep(k.x, k.y, dot(l, s.xyz));
        }
        let n_dot_l = clamp(dot(n, l), 0.0, 1.0);
        let shadow = placed_shadow(p, s.w > 0.5, n, world, frag_coord);
        if (n_dot_l > 0.0) {
            sum += c.rgb * attenuation * shadow * n_dot_l
                * brdf_blinn_phong(l, v, n, material.specular.rgb, material.shininess);
        }
    }
    return sum;
}

// three.js's PointLight(color, intensity, 0, 0) riding on the camera: decay 0
// means `getDistanceAttenuation` is 1 everywhere, so the irradiance is the
// colour x intensity and only the direction is per-pixel — from the fragment
// toward the camera. Zero when the scene has none.
fn headlight_irradiance(n: vec3<f32>, world: vec3<f32>) -> vec3<f32> {
    if (material.headlight.w < 0.5) {
        return vec3<f32>(0.0);
    }
    let to_camera = normalize(view.world_position - world);
    return material.headlight.rgb * clamp(dot(n, to_camera), 0.0, 1.0);
}

// three.js's hemisphere irradiance (`getHemisphereLightIrradiance`,
// lights_pars_begin.glsl.js): the sky and ground colours mixed by how much the
// normal faces the sky, with the same 0.5 * N.L + 0.5 weight. Zero when the
// scene has none.
fn hemisphere_irradiance(n: vec3<f32>) -> vec3<f32> {
    if (material.hemi_dir.w < 0.5) {
        return vec3<f32>(0.0);
    }
    let weight = 0.5 * dot(n, material.hemi_dir.xyz) + 0.5;
    return mix(material.hemi_ground.rgb, material.hemi_sky.rgb, weight);
}

// three.js `side: DoubleSide` (`normal_fragment_begin.glsl.js`): a back face
// is lit with its normal flipped. The def comes from the material's key, which
// also takes back-face culling off the pipeline; a single-sided material never
// sees a back face, so the flip is compiled out for it.
@if(DOUBLE_SIDED)
fn face_forward(n: vec3<f32>, front_facing: bool) -> vec3<f32> {
    return select(-n, n, front_facing);
}
@else
fn face_forward(n: vec3<f32>, front_facing: bool) -> vec3<f32> {
    // WGSL has no `let _ =`; the parameter is consumed without effect.
    return select(n, n, front_facing);
}

@fragment
fn fragment(vertex: VertexOutput, @builtin(front_facing) front_facing: bool) -> FragmentOutput {
    // three.js's color_fragment: `diffuseColor *= vColor` — a mesh that
    // carries COLOR_0 multiplies its vertex colours into everything that
    // follows. The member exists only under the VERTEX_COLORS def, which the
    // specialization pushes for exactly the meshes that carry the attribute
    // (without the def the member is absent, so the shader still compiles
    // for every colourless mesh).
    @if(VERTEX_COLORS)
    let vertex_tint = vertex.color;
    @else
    let vertex_tint = vec4<f32>(1.0, 1.0, 1.0, 1.0);
    // three.js's clipping_planes_fragment, which runs before anything is
    // shaded: a fragment on a plane's negative side (`Plane.distanceToPoint
    // < 0`) is discarded — where ANY plane cuts, unless the material asked
    // for the planes' intersection, and then only where EVERY one cuts. A
    // zero count is no plane, so a material a document names no plane for
    // keeps every fragment.
    var n_clipped = 0u;
    for (var i = 0u; i < 4u; i = i + 1u) {
        if (i >= u32(material.n_clips + 0.5)) {
            break;
        }
        let c = material.clips[i];
        if (dot(vertex.world_position.xyz, c.xyz) + c.w < 0.0) {
            n_clipped = n_clipped + 1u;
        }
    }
    let n_real = u32(material.n_clips + 0.5);
    if (n_real > 0u) {
        if (material.clip_intersection > 0.5) {
            if (n_clipped == n_real) {
                discard;
            }
        } else {
            if (n_clipped > 0u) {
                discard;
            }
        }
    }
    @if(VERTEX_UVS_A)
    // The texture sample is unconditional: bevy_pbr pushes VERTEX_UVS_A for
    // every mesh, so `vertex.uv` always exists, and the sampler's texture is
    // the fallback image for a material that names no texture (white).
    let sampled = textureSample(base_texture, base_sampler, vertex.uv);
    @else
    let sampled = vec4<f32>(1.0, 1.0, 1.0, 1.0);
    let albedo = material.base_color.rgb * sampled.rgb * vertex_tint.rgb;
    var rgb = albedo;
    if (material.mode == 3u) {
        // three.js MeshNormalMaterial: `0.5 + 0.5 * normal` where `normal` is
        // the VIEW-space normal (`normal_fragment_begin`'s `normalize(vNormal)`),
        // so the picture is the camera's frame, not the world's. The material
        // helper maps `[-1,1]` to `[0,1]` per channel and lets the output
        // colour space do the rest — the same encode every other mode gets.
        let n_world = face_forward(normalize(vertex.world_normal), front_facing);
        let n_view = normalize((view.view_from_world * vec4<f32>(n_world, 0.0)).xyz);
        rgb = vec3<f32>(0.5) + 0.5 * n_view;
    }
    if (material.mode == 5u) {
        // A mirror of the environment: three.js's `envmap_fragment` for a
        // MeshBasicMaterial with `envMap` and the default `combine: Multiply`
        // — `outgoingLight = diffuseColor.rgb * envColor`, with `envColor`
        // the environment read at `reflect(-viewDir, normal)`. An equirect
        // envMap is read through `equirectUv` (the same mapping as the sky);
        // the image is flipY'd like every three.js texture, so `1 - v`.
        let n_env = face_forward(normalize(vertex.world_normal), front_facing);
        let v_env = normalize(view.world_position - vertex.world_position.xyz);
        let reflected = reflect(-v_env, n_env);
        let env_uv = vec2<f32>(
            atan2(reflected.z, reflected.x) / (2.0 * PI) + 0.5,
            asin(clamp(reflected.y, -1.0, 1.0)) / PI + 0.5,
        );
        let env = textureSample(base_texture, base_sampler, vec2<f32>(env_uv.x, 1.0 - env_uv.y));
        // The material's colour, not the albedo: the texture here is the
        // sky, and `sampled` already read it once at the mesh's own UV.
        rgb = material.base_color.rgb * env.rgb;
    } else if (material.mode == 4u) {
        // The sky behind the scene, three.js's equirectangular background
        // shader verbatim (`background.glsl.js`: `vec2 uv = equirectUv(
        // vWorldDirection)`, `common.glsl.js`: `u = atan2(z, x) / 2pi + 0.5`,
        // `v = asin(y) / pi + 0.5`), with the direction fragment - camera in
        // world space, on a sphere centred on the camera. three.js's texture
        // is flipY'd so its v = 1 is the image's top row; a Bevy image's uv
        // (0, 0) is its top-left, hence `1 - v`. Six cube faces arrive here
        // already resampled into one equirect image, with the x mirror three.js
        // applies to file cubes (`WebGLBackground.js`, `_m`) folded in. The
        // background is not lit and not fogged in three.js; neither is this.
        let dir = normalize(vertex.world_position.xyz - view.world_position);
        let sky_uv = vec2<f32>(
            atan2(dir.z, dir.x) / (2.0 * PI) + 0.5,
            asin(clamp(dir.y, -1.0, 1.0)) / PI + 0.5,
        );
        let sky = textureSample(base_texture, base_sampler, vec2<f32>(sky_uv.x, 1.0 - sky_uv.y));
        // The background is tone-mapped in three.js too (`backgroundMesh`'s
        // material is `toneMapped`), and never fogged.
        var sky_rgb = sky.rgb * material.base_color.rgb;
        @if(TONEMAP_IN_SHADER) {
            sky_rgb = tone_mapping(vec4<f32>(sky_rgb, 1.0), view.color_grading).rgb;
        }
        return FragmentOutput(vec4<f32>(sky_rgb, 1.0));
    }
    // A post pass reads `vertex.uv`, which exists only in the UV-bearing
    // variant of this module. A line or point mesh (no UVs) compiles the
    // same shader WITHOUT that member — an unguarded read here fails the
    // whole module ("invalid field accessor `uv`") and every line board
    // goes black (measured, round 269: five boards red). The gate below
    // already keeps such a mesh off the screen material; this guard keeps
    // the module valid for them.
    @if(VERTEX_UVS_A)
        if (material.mode == 6u) {
            // A post-processing pass over a rendered image, three.js's own
            // `ShaderPass` fragment shaders transcribed verbatim (r185
            // `examples/jsm/shaders/`). The texture is what an offscreen camera —
            // or the main camera — last drew; the UV is the mesh's own. Which pass
            // rides in `shininess`, its parameters in `specular`.
            let p = material.specular.rgb;
            if (material.shininess < 0.5) {
                // DotScreenShader: `average * 10 - 5 + pattern()`, the pattern a
                // rotated sine screen at `scale` dots per `tSize` pixel.
                let s = sin(p.y);
                let c = cos(p.y);
                // `tSize` is three.js's own default, (256, 256) — a CONSTANT,
                // not the render size: the composer's targets are 1280x720 and
                // the shader still multiplies the UV by 256. Transcribing it
                // as the image's aspect made the screen coarser than three.js's.
                let t_size = vec2<f32>(256.0, 256.0);
                // `center` is the shader's default (0.5, 0.5).
                let tex = vertex.uv * t_size - vec2<f32>(0.5, 0.5);
                let point = vec2<f32>(c * tex.x - s * tex.y, s * tex.x + c * tex.y) * p.x;
                let pattern = (sin(point.x) * sin(point.y)) * 4.0;
                let color = sampled;
                let average = (color.r + color.g + color.b) / 3.0;
                return FragmentOutput(vec4<f32>(vec3<f32>(average * 10.0 - 5.0 + pattern), color.a));
            }
            // RGBShiftShader: the channels sampled at `vUv ± amount * (cos, sin)`.
            let offset = p.x * vec2<f32>(cos(p.y), sin(p.y));
            let cr = textureSample(base_texture, base_sampler, vertex.uv + offset);
            let cga = sampled;
            let cb = textureSample(base_texture, base_sampler, vertex.uv - offset);
            return FragmentOutput(vec4<f32>(cr.r, cga.g, cb.b, cga.a));
        }
    if (material.mode == 1u) {
        // three.js MeshLambertMaterial: albedo × (Σ light · max(N·L, 0) + ambient) / π.
        // A light's colour arrives premultiplied by its illuminance
        // (`render/light.rs`), and `direction_to_light` is already negated.
        // The ambient arrives the same way (`ambient_color` = colour ×
        // brightness) and three.js adds it straight into the irradiance
        // (`getAmbientLightIrradiance`, `lights_lambert_pars_fragment.glsl.js`),
        // so it joins the sum before the one division by π. Before this term
        // the lit modes dropped a scene's ambient light entirely — the same
        // silence as dropping a placed lamp, and the Lambert/Phong probes never
        // saw it because they had no ambient.
        let n = face_forward(normalize(vertex.world_normal), front_facing);
        var light_sum = vec3<f32>(0.0);
        let count = lights.n_directional_lights;
        let shadow_view_z = (view.view_from_world * vec4<f32>(vertex.world_position.xyz, 1.0)).z;
        for (var i: u32 = 0u; i < count; i = i + 1u) {
            let light = lights.directional_lights[i];
            let shadow = bevy_shadow(i, vec4<f32>(vertex.world_position.xyz, 1.0), n, shadow_view_z, vertex.position.xy);
            light_sum += light.color.rgb * shadow * clamp(dot(n, light.direction_to_light), 0.0, 1.0);
        }
        rgb = albedo * (light_sum + headlight_irradiance(n, vertex.world_position.xyz)
            + placed_irradiance(n, vertex.world_position.xyz, vertex.position.xy)
            + lights.ambient_color.rgb + hemisphere_irradiance(n)) / PI
            + material.emissive.rgb;
    } else if (material.mode == 2u) {
        // Phong: the Lambert diffuse above plus three.js's Blinn-Phong
        // highlight, which the fragment adds as `irradiance * BRDF * strength`
        // — irradiance being `N·L · light.color`, strength 1.
        let n = face_forward(normalize(vertex.world_normal), front_facing);
        let v = normalize(view.world_position - vertex.world_position.xyz);
        var diffuse_sum = vec3<f32>(0.0);
        var specular_sum = vec3<f32>(0.0);
        let count = lights.n_directional_lights;
        let shadow_view_z_p = (view.view_from_world * vec4<f32>(vertex.world_position.xyz, 1.0)).z;
        for (var i: u32 = 0u; i < count; i = i + 1u) {
            let light = lights.directional_lights[i];
            let shadow = bevy_shadow(i, vec4<f32>(vertex.world_position.xyz, 1.0), n, shadow_view_z_p, vertex.position.xy);
            let n_dot_l = clamp(dot(n, light.direction_to_light), 0.0, 1.0) * shadow;
            diffuse_sum += light.color.rgb * n_dot_l;
            if (n_dot_l > 0.0) {
                specular_sum += light.color.rgb * n_dot_l
                    * brdf_blinn_phong(light.direction_to_light, v, n, material.specular.rgb, material.shininess);
            }
        }
        // The ambient joins the diffuse the same way (three.js adds it to the
        // irradiance before both the diffuse and the specular read it).
        rgb = albedo * (diffuse_sum + headlight_irradiance(n, vertex.world_position.xyz)
            + placed_irradiance(n, vertex.world_position.xyz, vertex.position.xy)
            + lights.ambient_color.rgb + hemisphere_irradiance(n)) / PI
            + specular_sum + placed_specular(v, n, vertex.world_position.xyz, vertex.position.xy) + material.emissive.rgb;
    }
    // Every three.js material ends the same way (`meshlambert_frag` and
    // kin): `tonemapping_fragment` on the linear outgoing light, then
    // `colorspace_fragment`, then `fog_fragment` — the fog mixes in sRGB.
    // An LDR view tone-maps inside each material's shader in Bevy
    // (`TONEMAP_IN_SHADER`, what the PBR shader does), so the curve named in
    // the document is applied here, before the fog.
    @if(TONEMAP_IN_SHADER) {
        rgb = tone_mapping(vec4<f32>(rgb, 1.0), view.color_grading).rgb;
    }
    rgb = three_js_fog(rgb, vertex.world_position.xyz);
    // The alpha: three.js's lit materials end with `gl_FragColor = vec4(
    // outgoingLight, diffuseColor.a)` where `diffuseColor.a = opacity x texel.a`
    // (`meshlambert_frag` / `meshphong_frag`, `color_fragment`), and a
    // `transparent: true` material blends on it. glTF carries that as
    // `alphaMode: BLEND` with the opacity in `baseColorFactor.a`, which Bevy
    // hands over as `alpha_mode: Blend` and `base_color.a` — so the lit modes
    // write it and the pipeline blends. The unlit mode is the PBR shader's own
    // unlit branch, which forces alpha 1.0 for Opaque (its constructor refuses
    // the rest); it keeps writing 1.0.
    let alpha = material.base_color.a * sampled.a * vertex_tint.a;
    // three.js's `alphatest_fragment`: below `alphaTest` the fragment is
    // discarded, and above it the alpha map's green channel (which rode the
    // base texture's alpha through the glTF MASK export) scales the alpha.
    // The cutoff arrives in the uniform from the material's Mask mode; 0.0
    // means the example set no test and nothing here runs.
    if (material.alpha_test > 0.0) {
        let mapped = alpha * sampled.g;
        if (mapped < material.alpha_test) {
            discard;
        }
        return FragmentOutput(vec4<f32>(rgb, mapped));
    }
    return FragmentOutput(vec4<f32>(rgb, alpha));
}
