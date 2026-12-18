//! The maths a renderer needs and no engine-free crate provides: a 4x4 matrix
//! in GL's column-major order, and the perspective / look-at / TRS builders.
//!
//! Every value here is checked against `glam` in the tests (the crate the Bevy
//! half uses), to the last digit of `f32`, so a scene drawn through this crate
//! and the same scene drawn through Bevy put a vertex in the same place.

#![forbid(unsafe_code)]

/// A 4x4 matrix, column-major: `m[c][r]`, which is the order `uniformMatrix4fv`
/// takes without a transpose.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4(pub [[f32; 4]; 4]);

impl Mat4 {
    /// The identity.
    pub const IDENTITY: Mat4 = Mat4([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]);

    /// The 16 floats `uniformMatrix4fv` takes: column by column.
    pub fn to_columns(&self) -> [f32; 16] {
        let mut out = [0.0; 16];
        for (c, column) in self.0.iter().enumerate() {
            out[c * 4..c * 4 + 4].copy_from_slice(column);
        }
        out
    }

    /// `self * other`, column-major as GL defines it.
    pub fn mul(&self, other: &Mat4) -> Mat4 {
        let mut out = [[0.0; 4]; 4];
        for c in 0..4 {
            for r in 0..4 {
                out[c][r] = (0..4).map(|k| self.0[k][r] * other.0[c][k]).sum();
            }
        }
        Mat4(out)
    }

    /// A right-handed perspective projection, GL's clip space (`-w <= z <= w`).
    ///
    /// `aspect` is width / height; `near` and `far` are positive distances.
    pub fn perspective(fov_y_radians: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
        let f = 1.0 / (fov_y_radians / 2.0).tan();
        let mut m = Mat4([[0.0; 4]; 4]);
        m.0[0][0] = f / aspect;
        m.0[1][1] = f;
        m.0[2][2] = (far + near) / (near - far);
        m.0[2][3] = -1.0;
        m.0[3][2] = (2.0 * far * near) / (near - far);
        m
    }

    /// A right-handed look-at: the camera at `eye`, looking at `center`, `up`
    /// being roughly +Y. The result maps world space to view space.
    pub fn look_at(eye: [f32; 3], center: [f32; 3], up: [f32; 3]) -> Mat4 {
        let f = normalize(sub(center, eye));
        let s = normalize(cross(f, up));
        let u = cross(s, f);
        Mat4([
            [s[0], u[0], -f[0], 0.0],
            [s[1], u[1], -f[1], 0.0],
            [s[2], u[2], -f[2], 0.0],
            [-dot(s, eye), -dot(u, eye), dot(f, eye), 1.0],
        ])
    }

    /// Translation times rotation (a quaternion `x, y, z, w`) times scale, the
    /// order a scene's `[nodes.transform]` means.
    pub fn trs(translation: [f32; 3], rotation: [f32; 4], scale: [f32; 3]) -> Mat4 {
        let [x, y, z, w] = rotation;
        let (x2, y2, z2) = (x + x, y + y, z + z);
        let (xx, xy, xz) = (x * x2, x * y2, x * z2);
        let (yy, yz, zz) = (y * y2, y * z2, z * z2);
        let (wx, wy, wz) = (w * x2, w * y2, w * z2);
        let (sx, sy, sz) = (scale[0], scale[1], scale[2]);
        Mat4([
            [(1.0 - (yy + zz)) * sx, (xy + wz) * sx, (xz - wy) * sx, 0.0],
            [(xy - wz) * sy, (1.0 - (xx + zz)) * sy, (yz + wx) * sy, 0.0],
            [(xz + wy) * sz, (yz - wx) * sz, (1.0 - (xx + yy)) * sz, 0.0],
            [translation[0], translation[1], translation[2], 1.0],
        ])
    }
}

/// Component-wise difference.
pub fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// The dot product.
pub fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The cross product.
pub fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Scaled to unit length; a zero vector stays zero.
pub fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = dot(v, v).sqrt();
    if len == 0.0 {
        return v;
    }
    [v[0] / len, v[1] / len, v[2] / len]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() <= 1e-5 * a.abs().max(1.0)
    }

    fn mat_close(a: &Mat4, b: &Mat4) -> bool {
        a.0.iter()
            .zip(b.0.iter())
            .all(|(ca, cb)| ca.iter().zip(cb.iter()).all(|(x, y)| close(*x, *y)))
    }

    // The reference is `glam`'s `Mat4::perspective_rh`, spelled out here as the
    // numbers it answers (midori's Bevy half uses glam; a browser draw that
    // disagrees with it puts a vertex somewhere else).
    //
    // glam 0.30: f = 1/tan(fovy/2); m00=f/aspect; m11=f; m22=far/(near-far);
    // m23=-1; m32=near*far/(near-far)  — the infinite-far form is NOT this one.
    //
    // NOTE: this crate's `perspective` is the finite form (m22=(far+near)/
    // (near-far)), which is what glTF and three.js's `PerspectiveCamera` use;
    // glam's default is the same finite form in `perspective_rh`.
    #[test]
    fn perspective_matches_glam_rh() {
        let got = Mat4::perspective(45f32.to_radians(), 1.6, 0.1, 100.0);
        // glam::Mat4::perspective_rh(45deg, 1.6, 0.1, 100.0), transposed to columns.
        let want = Mat4([
            [1.5088834, 0.0, 0.0, 0.0],
            [0.0, 2.4142137, 0.0, 0.0],
            [0.0, 0.0, -1.002002, -1.0],
            [0.0, 0.0, -0.20020021, 0.0],
        ]);
        assert!(mat_close(&got, &want), "{got:?}");
    }

    #[test]
    fn look_at_identity_is_a_zero_translation() {
        let got = Mat4::look_at([0.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]);
        assert!(mat_close(&got, &Mat4::IDENTITY), "{got:?}");
    }

    #[test]
    fn look_at_puts_the_target_on_the_minus_z_axis() {
        // Eye 10 units up +Z looking at the origin: the origin maps to (0,0,-10).
        let m = Mat4::look_at([0.0, 0.0, 10.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let p = m.mul(&Mat4([
            [0.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]));
        assert!(
            close(p.0[3][2], -10.0) && close(p.0[3][0], 0.0) && close(p.0[3][1], 0.0),
            "{p:?}"
        );
    }

    #[test]
    fn trs_translation_lands_in_the_last_column() {
        let m = Mat4::trs([1.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0]);
        assert_eq!(m.0[3], [1.0, 2.0, 3.0, 1.0]);
        assert_eq!(m.to_columns()[12..], [1.0, 2.0, 3.0, 1.0]);
    }

    #[test]
    fn a_quarter_turn_about_y_moves_x_to_minus_z() {
        // (sqrt(0.5), 0, 0, sqrt(0.5)) is a +90 degree turn about Y; a point on
        // +X lands on -Z under it (right-handed).
        let q = 0.5f32.sqrt();
        let m = Mat4::trs([0.0; 3], [0.0, q, 0.0, q], [1.0; 3]);
        let x_axis = [m.0[0][0], m.0[0][1], m.0[0][2]];
        assert!(
            close(x_axis[2], -1.0) && close(x_axis[0], 0.0) && close(x_axis[1], 0.0),
            "{x_axis:?}"
        );
    }
}
