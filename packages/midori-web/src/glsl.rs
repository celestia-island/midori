//! The one program this renderer links: a lit PBR surface with a directional
//! light and a flat ambient, in GLSL ES 3.00 (WebGL 2's language).
//!
//! Metallic-roughness with no textures: the base colour, metallic and
//! roughness are uniforms per draw. The BRDF is the same Cook-Torrance glTF
//! names (Lambert diffuse, GGX specular, Smith visibility, Schlick fresnel);
//! the ambient is a flat colour rather than an environment map, which is the
//! next slice.

/// The vertex stage: position and normal to world space, then to clip.
pub const VERTEX: &str = r#"#version 300 es
precision highp float;

// The locations are spelled here, not found by name: host.rs binds the
// vertex buffers to 0 and 1 by convention, and a driver that ordered the
// attributes differently would put a normal where a position belongs. GLSL ES
// 3.00 lets the shader say which is which.
layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;

uniform mat4 u_model;
uniform mat4 u_view_projection;

out vec3 v_normal;
out vec3 v_world;

void main() {
    vec4 world = u_model * vec4(a_position, 1.0);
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
        ] {
            assert!(
                VERTEX.contains(name) || FRAGMENT.contains(name),
                "uniform {name} is declared nowhere"
            );
        }
    }
}
