//! The one program this renderer links: a lit PBR surface with a directional
//! light and a flat ambient, in GLSL ES 3.00 (WebGL 2's language).
//!
//! Metallic-roughness with no textures: the base colour, metallic and
//! roughness are uniforms per draw. The BRDF is the same Cook-Torrance glTF
//! names (Lambert diffuse, GGX specular, Smith visibility, Schlick fresnel);
//! the ambient is a flat colour rather than an environment map, which is the
//! next slice.
//!
//! Morph targets: the vertex is the base position plus each target's delta
//! times its weight (`u_morph[i]`, one per slot, set by every draw). The
//! normal is **not** morphed — a target's NORMAL delta is read by `gltf` and
//! kept, and the lighting of a bent surface is the slice that applies it.

/// The vertex stage: position and normal to world space, then to clip.
pub const VERTEX: &str = r#"#version 300 es
precision highp float;

// The locations are spelled here, not found by name: host.rs binds the
// vertex buffers to 0 and 1 by convention, and a driver that ordered the
// attributes differently would put a normal where a position belongs. GLSL ES
// 3.00 lets the shader say which is which. The morph deltas follow at 2..5
// (gl::MORPH_LOCATION), one slot per target.
layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec3 a_morph0;
layout(location = 3) in vec3 a_morph1;
layout(location = 4) in vec3 a_morph2;
layout(location = 5) in vec3 a_morph3;

uniform mat4 u_model;
uniform mat4 u_view_projection;
uniform float u_morph[4];

out vec3 v_normal;
out vec3 v_world;

void main() {
    // Each slot spelled out rather than a loop: the deltas are four separate
    // attributes (GLSL ES 3.00 has no attribute arrays), and the glsl tests
    // read these very terms back.
    vec3 position = a_position
        + u_morph[0] * a_morph0
        + u_morph[1] * a_morph1
        + u_morph[2] * a_morph2
        + u_morph[3] * a_morph3;
    vec4 world = u_model * vec4(position, 1.0);
    v_world = world.xyz;
    // The normal matrix is the model's upper-left 3x3 with scale divided out;
    // for the uniform scales a scene uses, renormalising after the transform
    // is the same thing and costs less than a mat3 inverse.
    v_normal = normalize(mat3(u_model) * a_normal);
    gl_Position = u_view_projection * world;
}
"#;

/// The fragment stage: a Cook-Torrance surface under one sun and a flat ambient.
pub const FRAGMENT: &str = r#"#version 300 es
precision highp float;

in vec3 v_normal;
in vec3 v_world;

uniform vec4 u_base_color;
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
    vec3 f0 = mix(vec3(0.04), u_base_color.rgb, u_metallic);
    float alpha = u_roughness * u_roughness;

    vec3 color = u_ambient * u_base_color.rgb * (1.0 - u_metallic);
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
        vec3 diffuse = kd * u_base_color.rgb / PI;
        vec3 radiance = u_sun_color * u_sun_intensity;
        color += (diffuse + specular) * radiance * n_dot_l;
    }

    // A flat tonemap so a 3.0-intensity sun does not clip to white on the
    // lit face: Reinhard in linear, then the sRGB transfer the canvas expects.
    color = color / (color + vec3(1.0));
    color = pow(color, vec3(1.0 / 2.2));
    o_color = vec4(color, u_base_color.a);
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

    #[test]
    fn every_uniform_the_vertex_sets_the_fragment_reads_by_the_same_name() {
        // The names the Rust side sets, so a renamed uniform reds here rather
        // than at a `getUniformLocation` that answers none on a real browser.
        for name in [
            "u_model",
            "u_view_projection",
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
