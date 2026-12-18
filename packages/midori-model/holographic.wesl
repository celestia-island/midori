// The holographic ghost: chest's scan-line surface, moved to WGSL.
//
// The maths is `holoFragment` in shittim-chest
// (`packages/webui/src/services/three/shaders.ts`) term for term, in the same
// order: a fresnel rim softened by screen-space derivatives, then — in WORLD
// space, so the bands ride the geometry whatever its transform — a slow broad
// scan band, a fast thin flow pulse, and a breathing brightness. Every one of
// them is scaled by the scan strength, so a strength of 0 is a still surface.
//
// Two things differ from the GLSL, and both are about where the colour ends
// up rather than what it is:
//
//   * three.js writes `pow(color, 1/2.2)` into a plain framebuffer. Bevy's
//     target is an sRGB texture and the GPU does that encoding on write (see
//     `main_pass_post_lighting_processing` in bevy_pbr), so this hands Bevy
//     the LINEAR colour. Encoding here would encode twice.
//   * three.js shows `pow(color, 1/2.2) * alpha` and *adds it to the
//     framebuffer in that display space* (`AdditiveBlending`, not
//     premultiplied: `blendFuncSeparate(SRC_ALPHA, ONE, ONE, ONE)`). Bevy adds
//     in linear light and the GPU encodes on write. The two agree only where
//     the transfer function is a straight line: a ghost's face (alpha 0.05)
//     came out 18/255 the linear way and 7/255 the display way — measured, the
//     same pixel, both engines. So this hands Bevy the *linear value that
//     encodes to three.js's source term*: the two source terms are then equal
//     pixel for pixel. What is left is the sum: Bevy encodes `src + dst` in
//     linear light, three.js adds them encoded, so over a backdrop that is
//     already lit the result is a little lower here (the error is the
//     curvature of sRGB; on this board the backdrop under the ghost is under
//     0.3, and the two pictures of it are compared in the board spec).
//
// The surface is not tone-mapped in either engine: chest's shader includes no
// tone-mapping chunk, and a custom material in Bevy applies none.

import bevy_pbr::render::forward_io::{FragmentOutput, VertexOutput};
import bevy_pbr::render::mesh_view_bindings::view;

/// The material's binding, as `HolographicMaterial` lays it out.
struct GhostUniform {
    /// accent * 0.12: the near-black the model's faces show.
    inner_color: vec4<f32>,
    /// The accent itself, on the rim.
    edge_color: vec4<f32>,
    /// The accent 40% toward white: the slow scan band.
    scan_color: vec4<f32>,
    /// The accent 70% toward white: the fast flow pulse.
    flow_color: vec4<f32>,
    /// (time in seconds, core alpha, edge alpha, scan strength)
    params: vec4<f32>,
    /// (fresnel power, 0, 0, 0)
    fresnel: vec4<f32>,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> ghost: GhostUniform;

/// `smoothstep` with its edges either way round. WGSL leaves a reversed pair
/// undefined, so spell out the same polynomial the browser's GLSL driver
/// evaluates: this is exactly `1 - smoothstep(e1, e0, x)`, including both
/// endpoints, without asking the GPU to interpret reversed edges.
fn edge(e0: f32, e1: f32, x: f32) -> f32 {
    if (e0 <= e1) {
        return smoothstep(e0, e1, x);
    }
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

/// The inverse of the sRGB transfer function, channel by channel.
fn srgb_to_linear(shown: vec3<f32>) -> vec3<f32> {
    return select(
        pow((shown + vec3<f32>(0.055)) / vec3<f32>(1.055), vec3<f32>(2.4)),
        shown * vec3<f32>(12.92),
        shown <= vec3<f32>(0.0031308),
    );
}

@fragment
fn fragment(mesh: VertexOutput) -> FragmentOutput {
    let world_position = mesh.world_position.xyz;
    // chest takes the absolute value: a face seen from behind rims the same.
    let normal = normalize(mesh.world_normal);
    let to_camera = normalize(view.world_position - world_position);
    let n_dot_v = abs(dot(normal, to_camera));

    let time = ghost.params.x;
    let core_alpha = ghost.params.y;
    let edge_alpha = ghost.params.z;
    let scan_strength = ghost.params.w;

    let fresnel = pow(max(1.0 - n_dot_v, 0.0), ghost.fresnel.x);

    // Silhouette softening: a rim that lands where the world position changes
    // fast across a pixel is kept from aliasing at a geometry edge.
    let step_x = length(dpdx(world_position));
    let step_y = length(dpdy(world_position));
    let edge_hardness = clamp((step_x + step_y) * 15.0, 0.0, 1.0);
    let soft_edge_mask = pow(1.0 - edge_hardness, 6.0);
    let mask = max(soft_edge_mask, 0.06);
    let rim = fresnel * mask;

    var color = mix(ghost.inner_color.rgb, ghost.edge_color.rgb, vec3<f32>(rim));
    var alpha = mix(core_alpha, edge_alpha, rim);

    // World-space bands along the diagonal: slow and broad one way, fast and
    // thin the other.
    let diagonal = world_position.x * 0.15 + world_position.z * 0.15;
    let band = fract(diagonal * 6.0 - time * 1.2);
    let band_line = smoothstep(0.93, 0.97, band) + edge(0.03, 0.0, band);
    let pulse = fract(diagonal * 20.0 + time * 2.0);
    let pulse_line = smoothstep(0.96, 0.98, pulse);

    // The whole surface breathes; the lines ride the rim harder than the faces.
    let breathing = 1.0 + scan_strength * (0.5 + sin(time * 4.0) * 1.25);
    let band_boost = (0.25 + 0.45 * rim) * scan_strength;
    let pulse_boost = (0.12 + 0.20 * rim) * scan_strength;

    color = color * breathing
        + ghost.scan_color.rgb * band_line * band_boost
        + ghost.flow_color.rgb * pulse_line * pulse_boost;
    alpha = alpha + (band_line * band_boost + pulse_line * pulse_boost) * 0.5;

    // What three.js puts on screen for this fragment, in display space…
    let shown = pow(max(color, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2)) * clamp(alpha, 0.0, 1.0);
    // …and the linear value Bevy encodes to exactly that (see the note at the
    // top of the file). Alpha zero: the sum is the premultiplied-add state's.
    return FragmentOutput(vec4<f32>(srgb_to_linear(shown), 0.0));
}
