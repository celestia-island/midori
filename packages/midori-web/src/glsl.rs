//! The one program this renderer links: a lit PBR surface with a directional
//! light and a flat ambient, in GLSL ES 3.00 (WebGL 2's language).
//!
//! Metallic-roughness: the base colour is its factor uniform times the one
//! `sampler2D` at texture coordinates `v_uv`, and metallic and roughness are
//! uniforms per draw. The BRDF is the same Cook-Torrance glTF names (Lambert
//! diffuse, GGX specular, Smith visibility, Schlick fresnel); the ambient is a
//! flat colour rather than an environment map, which is the next slice.
//!
//! The sampler is **unconditional**: every mesh binds a texture to unit 0 (its
//! glb's base-colour PNG or JPEG, or `gl`'s 1×1 white fallback when the file
//! names none), so there is no "has texture" uniform and no branch. The texture
//! is uploaded with the `SRGB8_ALPHA8` internal format, so the sRGB bytes the
//! file carries arrive in the fragment stage **linear**: WebGL 2 converts on
//! sample, filtering and mip levels included (OpenGL ES 3.0 §3.8.16). The
//! shader multiplies that linear texel by `u_base_color_factor`, which is linear
//! too — glTF's `baseColorFactor` is a linear value, and the document's
//! `#rrggbb` colours are converted on the CPU side before the uniform. The
//! product is the albedo, and the fragment's alpha is the product's alpha
//! (`baseColorFactor.a` × the texel's), which is glTF's component-wise
//! multiply.
//!
//! Morph targets: the vertex is the base position plus each target's delta
//! times its weight (`u_morph[i]`, one per slot, set by every draw). The
//! normal is **not** morphed — a target's NORMAL delta is read by `gltf` and
//! kept, and the lighting of a bent surface is the slice that applies it.
//!
//! Skinning: after the morph deltas, the vertex is weighted by its four joint
//! slots — `a_joints0` names a slot, `a_weights0` weighs it, and `u_joints[slot]`
//! is that joint's global transform times its inverse bind matrix, uploaded by
//! every draw. glTF puts morphing before skinning (a target moves the vertex in
//! object space, then the skin carries it), and the normal is carried by the
//! same weighted matrix — accurate for the rigid joints a minimal fixture has,
//! approximate for a joint that scales its children unevenly.

/// The vertex stage: position and normal to world space, then to clip.
pub const VERTEX: &str = r#"#version 300 es
precision highp float;

// The locations are spelled here, not found by name: host.rs binds the
// vertex buffers to 0 and 1 by convention, and a driver that ordered the
// attributes differently would put a normal where a position belongs. GLSL ES
// 3.00 lets the shader say which is which. The morph deltas follow at 2..5
// (gl::MORPH_LOCATION), one slot per target, a skin's joint indices and
// weights at 6 and 7 (gl::JOINTS_LOCATION, gl::WEIGHTS_LOCATION), and the
// base-colour texture's coordinates at 8 (gl::UV_LOCATION).
layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec3 a_morph0;
layout(location = 3) in vec3 a_morph1;
layout(location = 4) in vec3 a_morph2;
layout(location = 5) in vec3 a_morph3;
layout(location = 6) in vec4 a_joints0;
layout(location = 7) in vec4 a_weights0;
layout(location = 8) in vec2 a_uv0;

uniform mat4 u_model;
uniform mat4 u_view_projection;
uniform float u_morph[4];
// One matrix per joint slot, at most gltf::MAX_JOINTS of them; every draw
// uploads all of them, the slots it has no joint for being the identity.
uniform mat4 u_joints[32];

out vec3 v_normal;
out vec3 v_world;
out vec2 v_uv;

// A joint index rides in a float attribute (the host's one attribute op is
// the floating-point vertexAttribPointer), so it is rounded back to an int —
// an index a u16 can hold is exact in a float, and the reader refused any
// vertex whose index is past the draw's palette.
int joint_at(float slot) {
    return int(slot + 0.5);
}

void main() {
    // Each slot spelled out rather than a loop: the deltas are four separate
    // attributes (GLSL ES 3.00 has no attribute arrays), and the glsl tests
    // read these very terms back.
    vec3 position = a_position
        + u_morph[0] * a_morph0
        + u_morph[1] * a_morph1
        + u_morph[2] * a_morph2
        + u_morph[3] * a_morph3;
    // glTF morphs in object space and skins after: the four weighted joint
    // matrices carry the morphed vertex. A mesh with no skin has both
    // attributes disabled, and GL's default for a disabled attribute is
    // `(0,0,0,1)` for every slot — so the joint slot reads (0,0,0,1) and `.w`
    // names joint **1** at weight 1. `gl` uploads the identity in every
    // `u_joints` slot, which is what makes that harmless.
    mat4 skin = u_joints[joint_at(a_joints0.x)] * a_weights0.x
        + u_joints[joint_at(a_joints0.y)] * a_weights0.y
        + u_joints[joint_at(a_joints0.z)] * a_weights0.z
        + u_joints[joint_at(a_joints0.w)] * a_weights0.w;
    vec4 world = u_model * skin * vec4(position, 1.0);
    v_world = world.xyz;
    // The normal matrix is the model's upper-left 3x3 with scale divided out;
    // for the uniform scales a scene uses, renormalising after the transform
    // is the same thing and costs less than a mat3 inverse. The skin's upper
    // 3x3 goes with it, in the same weighted sum.
    v_normal = normalize(mat3(u_model) * mat3(skin) * a_normal);
    // The UV passes through untouched; a mesh with no TEXCOORD_0 has the slot
    // disabled and reads GL's (0,0,0,1), so v_uv is (0,0) — and such a mesh
    // carries no texture either, only the 1×1 white fallback.
    v_uv = a_uv0;
    gl_Position = u_view_projection * world;
}
"#;

/// The fragment stage: a Cook-Torrance surface under one sun and a flat ambient.
pub const FRAGMENT: &str = r#"#version 300 es
precision highp float;

in vec3 v_normal;
in vec3 v_world;
in vec2 v_uv;

// The factor the draw starts its base colour from — the glb material's
// `baseColorFactor` (linear, glTF's default [1,1,1,1]) or the document's
// `color` (already linear) — and the sampler every draw binds to texture unit
// 0 (its glb's base-colour texture, or the 1×1 white fallback). The texel is
// linear because the texture's internal format is SRGB8_ALPHA8 — see the
// module docs.
uniform vec4 u_base_color_factor;
uniform sampler2D u_base_color;
uniform float u_metallic;
uniform float u_roughness;
uniform vec3 u_eye;
uniform vec3 u_ambient;
uniform vec3 u_sun_direction;
uniform vec3 u_sun_color;
uniform float u_sun_intensity;
uniform int u_has_sun;

out vec4 o_color;

const float PI = 3.14159265358979;

// GGX / Trowbridge-Reitz distribution.
float d_ggx(float n_dot_h, float alpha) {
    float a2 = alpha * alpha;
    float denom = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * denom * denom);
}

// Smith's geometry term, Schlick-GGX with k direct-lit.
float g_smith(float n_dot_v, float n_dot_l, float roughness) {
    float k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    float gv = n_dot_v / (n_dot_v * (1.0 - k) + k);
    float gl = n_dot_l / (n_dot_l * (1.0 - k) + k);
    return gv * gl;
}

// Schlick's fresnel with F0 from metallic: a dielectric's 0.04, a metal's base.
vec3 fresnel(float v_dot_h, vec3 f0) {
    return f0 + (1.0 - f0) * pow(1.0 - v_dot_h, 5.0);
}

void main() {
    vec3 n = normalize(v_normal);
    vec3 v = normalize(u_eye - v_world);
    // glTF: base colour = baseColorFactor × baseColorTexture, component-wise,
    // alpha included, with both sides linear by the time they meet here.
    vec4 base_color = u_base_color_factor * texture(u_base_color, v_uv);
    vec3 albedo = base_color.rgb;
    vec3 f0 = mix(vec3(0.04), albedo, u_metallic);
    float alpha = u_roughness * u_roughness;

    vec3 color = u_ambient * albedo * (1.0 - u_metallic);
    if (u_has_sun == 1) {
        vec3 l = normalize(-u_sun_direction);
        vec3 h = normalize(v + l);
        float n_dot_l = max(dot(n, l), 0.0);
        float n_dot_v = max(dot(n, v), 0.0);
        float n_dot_h = max(dot(n, h), 0.0);
        float v_dot_h = max(dot(v, h), 0.0);
        vec3 f = fresnel(v_dot_h, f0);
        float d = d_ggx(n_dot_h, alpha);
        float g = g_smith(n_dot_v, n_dot_l, u_roughness);
        vec3 specular = (d * g * f) / max(4.0 * n_dot_v * n_dot_l, 0.001);
        vec3 kd = (1.0 - f) * (1.0 - u_metallic);
        vec3 diffuse = kd * albedo / PI;
        vec3 radiance = u_sun_color * u_sun_intensity;
        color += (diffuse + specular) * radiance * n_dot_l;
    }

    // A flat tonemap so a 3.0-intensity sun does not clip to white on the
    // lit face: Reinhard in linear, then the sRGB transfer the canvas expects.
    color = color / (color + vec3(1.0));
    color = pow(color, vec3(1.0 / 2.2));
    o_color = vec4(color, base_color.a);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_shaders_declare_glsl_es_300() {
        assert!(VERTEX.starts_with("#version 300 es"));
        assert!(FRAGMENT.starts_with("#version 300 es"));
    }

    // host.rs binds the vertex buffers to these numbers by hand; a shader
    // that stopped spelling them would get its attributes in whatever order the
    // driver picked, and a normal would land where a position belongs.
    //
    // MUT:glsl-uv-location-nine — spelling `a_uv0` at 9 instead of
    // `UV_LOCATION` (8) reds the `a_uv0` assertion below.
    #[test]
    fn the_attribute_locations_are_spelled_and_match_what_the_host_binds() {
        assert!(VERTEX.contains("layout(location = 0) in vec3 a_position"));
        assert!(VERTEX.contains("layout(location = 1) in vec3 a_normal"));
        // The morph slots are the ones `gl` binds from `MORPH_LOCATION`: a
        // shader that spelled another number would move the wrong delta.
        for slot in 0..crate::gltf::MAX_MORPH {
            let at = crate::gl::MORPH_LOCATION as usize + slot;
            assert!(
                VERTEX.contains(&format!("layout(location = {at}) in vec3 a_morph{slot}")),
                "a_morph{slot} is not at location {at}"
            );
        }
        // And the skin's two, at the numbers `gl` builds the VAO with.
        let joints = crate::gl::JOINTS_LOCATION;
        let weights = crate::gl::WEIGHTS_LOCATION;
        assert!(
            VERTEX.contains(&format!("layout(location = {joints}) in vec4 a_joints0")),
            "a_joints0 is not at location {joints}"
        );
        assert!(
            VERTEX.contains(&format!("layout(location = {weights}) in vec4 a_weights0")),
            "a_weights0 is not at location {weights}"
        );
        // The two slots are distinct and inside the sixteen a WebGL 2 context
        // guarantees, together with every attribute the shader declares.
        assert_ne!(joints, weights);
        // And the texture coordinates, at the number `gl` binds TEXCOORD_0 to.
        let uv = crate::gl::UV_LOCATION;
        assert!(
            VERTEX.contains(&format!("layout(location = {uv}) in vec2 a_uv0")),
            "a_uv0 is not at location {uv}"
        );
        assert_ne!(uv, weights);
        assert!(uv < 16, "nine slots used, sixteen guaranteed");
    }

    // The vertex stage carries the base-colour texture's coordinate unchanged
    // from the attribute to the fragment stage, and both stages name it
    // `v_uv`: a vertex stage that declared `a_uv0` and never wrote it out
    // would leave the fragment sampling `(0,0)` at every pixel — a flat colour
    // no test of the attribute or the uniform names could tell from a texture.
    //
    // MUT:glsl-uv-not-written — deleting `v_uv = a_uv0;` reds this.
    #[test]
    fn the_vertex_shader_passes_the_uv_through_at_location_eight() {
        assert!(VERTEX.contains("in vec2 a_uv0;"));
        assert!(VERTEX.contains("out vec2 v_uv;"));
        assert!(
            VERTEX.contains("v_uv = a_uv0;"),
            "the vertex stage does not pass the UV through"
        );
        assert!(
            FRAGMENT.contains("in vec2 v_uv;"),
            "the fragment stage does not read the UV"
        );
        assert_eq!(
            VERTEX.matches("v_uv =").count(),
            1,
            "one assignment, not a second one overwriting it"
        );
    }

    // The fragment stage multiplies the factor uniform by the sampled texel —
    // the whole vec4, so the alpha multiplies too, which is glTF's
    // component-wise baseColorFactor × baseColorTexture. A shader that renamed
    // the vec4 uniform to `u_base_color_factor` and left a `u_base_color.rgb`
    // term behind would not link at all, and a shader that sampled the texture
    // and never multiplied it would draw the white fallback for every texture.
    //
    // MUT:glsl-albedo-untextured — dropping
    // `* texture(u_base_color, v_uv)` from the base-colour line reds the term
    // assertion.
    // MUT:glsl-alpha-drops-texel — writing `u_base_color_factor.a` as the
    // fragment's alpha instead of `base_color.a` reds the alpha assertion.
    #[test]
    fn the_fragment_shader_samples_the_base_color_texture() {
        assert!(
            FRAGMENT.contains("uniform vec4 u_base_color_factor;"),
            "the factor uniform is declared"
        );
        assert!(
            FRAGMENT.contains("uniform sampler2D u_base_color;"),
            "the sampler is declared"
        );
        assert!(
            FRAGMENT
                .contains("vec4 base_color = u_base_color_factor * texture(u_base_color, v_uv);"),
            "the base colour is the factor times the sampled texel, alpha included"
        );
        assert!(
            FRAGMENT.contains("vec3 albedo = base_color.rgb;"),
            "the albedo is the product's rgb"
        );
        // The old vec4's name is gone: no term may read the sampler as a vec4.
        assert!(
            !FRAGMENT.contains("u_base_color.rgb") && !FRAGMENT.contains("u_base_color.a"),
            "a leftover u_base_color.rgb/.a term is the sampler read as a vector"
        );
        // The three later uses read that albedo rather than the factor's rgb
        // again: a factor-only f0, ambient or diffuse keeps the albedo line
        // green while ignoring the texture in that term.
        //
        // MUT:glsl-f0-untextured — mixing u_base_color_factor.rgb into f0 reds
        // the f0 term. MUT:glsl-ambient-untextured — multiplying the ambient by
        // the factor reds the ambient term. MUT:glsl-diffuse-untextured — using
        // the factor in diffuse reds the diffuse term.
        for term in [
            "vec3 f0 = mix(vec3(0.04), albedo, u_metallic);",
            "vec3 color = u_ambient * albedo * (1.0 - u_metallic);",
            "vec3 diffuse = kd * albedo / PI;",
        ] {
            assert!(FRAGMENT.contains(term), "missing {term:?}");
        }
        assert_eq!(
            FRAGMENT.matches("u_base_color_factor.rgb").count(),
            0,
            "the factor is read as the whole vec4, not its rgb alone"
        );
        // The alpha is the product's: the factor's alpha times the texel's,
        // which is what glTF's component-wise multiply says. A stage that wrote
        // only the factor's alpha would drop a texture's transparency.
        assert!(
            FRAGMENT.contains("o_color = vec4(color, base_color.a);"),
            "the fragment's alpha is the factor's times the texel's"
        );
    }

    // The vertex stage weighs every slot by its own uniform, each term spelled
    // out (a loop indexing the attribute array is not GLSL ES 3.00). A shader
    // that declared the attributes and the uniform and never multiplied them
    // would pass the location and name tests and draw a still mesh.
    //
    // MUT:glsl-no-morph-term — dropping one `+ u_morph[i] * a_morphi` line
    // reds this, and drops that slot's name from the uniform test too.
    #[test]
    fn the_vertex_shader_weighs_each_morph_slot_by_its_own_uniform() {
        for slot in 0..crate::gltf::MAX_MORPH {
            let term = format!("+ u_morph[{slot}] * a_morph{slot}");
            assert!(
                VERTEX.contains(&term),
                "no term {term:?} in the vertex stage"
            );
        }
        assert_eq!(
            VERTEX.matches("* a_morph").count(),
            crate::gltf::MAX_MORPH,
            "and no slot is weighed twice"
        );
        // The array is as long as the slot count the Rust side looks up: a
        // fifth slot in `Program` would ask for a uniform the shader has not
        // got, and the real `getUniformLocation` answers none.
        assert!(
            VERTEX.contains(&format!(
                "uniform float u_morph[{}];",
                crate::gltf::MAX_MORPH
            )),
            "the array is spelled with MAX_MORPH's value"
        );
    }

    // The skin terms: every joint slot weighs an element of the attribute pair,
    // and the palette's length is the Rust constant's. A shader that declared
    // the attributes and never weighted them would pass the location and name
    // tests and draw a still mesh — which is the bug a bind-pose fixture cannot
    // see, so this test reads the terms.
    //
    // MUT:glsl-skin-single-slot — dropping three of the four weighted terms reds
    // the first count (the vertex would follow slot 0 alone).
    // MUT:glsl-skin-weight-dropped — summing the matrices without
    // " * a_weights0" reds the term assertion.
    #[test]
    fn the_vertex_shader_weighs_four_joint_slots_by_their_weights() {
        for slot in ["x", "y", "z", "w"] {
            let matrix = format!("u_joints[joint_at(a_joints0.{slot})]");
            let term = format!("{matrix} * a_weights0.{slot}");
            assert!(
                VERTEX.contains(&term),
                "no term {term:?} in the vertex stage"
            );
        }
        assert_eq!(
            VERTEX.matches("u_joints[joint_at(").count(),
            4,
            "four slots, each weighed once"
        );
        // The array is as long as the constant the Rust side looks locations up
        // by: a longer shader array would leave the Rust loop short, and a
        // shorter one would have the real getUniformLocation answer none.
        assert!(
            VERTEX.contains(&format!(
                "uniform mat4 u_joints[{}];",
                crate::gltf::MAX_JOINTS
            )),
            "the array is spelled with MAX_JOINTS's value"
        );
        // A joint index rides in a float attribute, so the shader rounds it back
        // to an integer: indexing a uniform array with a float is not GLSL.
        assert!(
            VERTEX.contains("int(slot + 0.5)"),
            "the joint index is rounded to an int"
        );
    }

    // glTF morphes in object space and skins afterwards: the vertex the skin
    // carries is the one the morph terms moved. A shader that skinned
    // "a_position" directly would drop every morph on a skinned mesh, and a
    // shader that skinned the morphed vertex and then ... applied u_model after
    // is the order this asserts.
    //
    // MUT:glsl-skin-before-morph — skinning "a_position" instead of "position"
    // reds the world-term assertion.
    #[test]
    fn the_vertex_shader_skins_the_morphed_vertex_after_morphing_it() {
        assert!(
            VERTEX.contains("vec4 world = u_model * skin * vec4(position, 1.0);"),
            "the skinned vertex is the morphed one, then the model"
        );
        // The normal goes through the same weighted matrix (its upper 3x3) and
        // the model's, then is renormalised.
        assert!(
            VERTEX.contains("mat3(u_model) * mat3(skin) * a_normal"),
            "the normal is carried by the skin's own upper-left 3x3"
        );
    }
    #[test]
    fn every_uniform_the_vertex_sets_the_fragment_reads_by_the_same_name() {
        // The names the Rust side sets, so a renamed uniform reds here rather
        // than at a `getUniformLocation` that answers none on a real browser.
        for name in [
            "u_model",
            "u_view_projection",
            "u_base_color_factor",
            "u_base_color",
            "u_metallic",
            "u_roughness",
            "u_eye",
            "u_ambient",
            "u_sun_direction",
            "u_sun_color",
            "u_sun_intensity",
            "u_has_sun",
            "u_morph[0]",
            "u_morph[1]",
            "u_morph[2]",
            "u_morph[3]",
        ] {
            assert!(
                VERTEX.contains(name) || FRAGMENT.contains(name),
                "uniform {name} is declared nowhere"
            );
        }
    }
}
