//! What a scene document says to draw, as a list the renderer can walk.
//!
//! The renderer does not read TOML: it reads this. Keeping the two apart is
//! what lets the draw list be checked without a platform — the tests below
//! read the repository's own scenes and pin what each one asks for.

#![forbid(unsafe_code)]

use midori_scene::{SceneDocument, TransformSpec};

/// One thing to draw: a mesh at a transform, with its material.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Draw {
    pub node_id: String,
    pub asset: String,
    pub model: [[f32; 4]; 4],
    /// The document's `color` for this draw, sRGB-decoded to linear, or the
    /// fallback grey `[0.8, 0.8, 0.8, 1.0]` when the document writes none.
    /// `gl::draw_frame` uses it only for a mesh with no glTF material base
    /// colour (`MeshOnGpu::base_color_factor == None`): when the file's
    /// primitive names a material with a `baseColorTexture` or a written
    /// `baseColorFactor`, the file's factor is the draw's base colour. That is
    /// native's `native = true` / `material = "native"` look (midori-model's
    /// `ModelConfig::native` keeps the file's materials, and `ModelTint` is
    /// applied only when no role and not native); this component has no flat
    /// switch, so the file wins whenever it names a material colour and the
    /// document's `color` is the material-less fallback.
    pub base_color: [f32; 4],
    /// The document's `metallic` channel (default 0.0) and `roughness`
    /// (default 0.8). `gl::draw_frame` uses them only for a mesh with no glTF
    /// metallic-roughness pair (`MeshOnGpu::metallic_roughness == None`): when
    /// the file names a `metallicRoughnessTexture` or writes either factor, the
    /// file's pair is the draw's — the same file-wins-else-document rule
    /// `base_color` follows, and why a material-less glb's picture does not
    /// move.
    pub metallic: f32,
    pub roughness: f32,
    /// The morph weights, one per target the mesh carries, in the glb's
    /// slot order; empty for a mesh with none. The length is the answer
    /// `morph_of` gives — see `frame`.
    pub morph: Vec<f32>,
    /// The skin palette, one matrix per joint in the glb's own joint order
    /// (`gl::u_joints`); empty for a mesh with no skin. The length is the
    /// answer `joints_of` gives — see `frame`.
    pub joints: Vec<Mat4>,
}

/// A directional light: where it points and how bright.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Sun {
    pub direction: [f32; 3],
    pub color: [f32; 3],
    pub intensity: f32,
}

/// Everything a frame needs, resolved from the document.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub background: [f32; 4],
    pub view: [[f32; 4]; 4],
    pub projection: [[f32; 4]; 4],
    pub eye: [f32; 3],
    pub ambient: [f32; 3],
    pub sun: Option<Sun>,
    pub draws: Vec<Draw>,
}

/// A 4x4 matrix, column-major, as the scene and the GPU both want it.
pub type Mat4 = [[f32; 4]; 4];

/// Read a colour the document spells (`#rrggbb`), as linear RGB in 0..1.
///
/// The document's colours are sRGB (they are what a browser paints); the
/// shader wants linear, so the gamma is undone here and the shader never
/// thinks about it. An unparseable colour is white, said by name in the
/// `SceneIssue` the document's own validation would have raised.
pub fn srgb_to_linear(hex: &str) -> [f32; 3] {
    let hex = hex.trim_start_matches('#');
    let byte =
        |at: usize| u8::from_str_radix(hex.get(at..at + 2).unwrap_or("ff"), 16).unwrap_or(255);
    let to_linear = |c: u8| {
        let s = c as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    if hex.len() < 6 {
        return [1.0, 1.0, 1.0];
    }
    [to_linear(byte(0)), to_linear(byte(2)), to_linear(byte(4))]
}

/// A config key's string, when it is one.
fn str_of(config: &midori_scene::RawConfig, key: &str) -> Option<String> {
    config.get(key).and_then(|v| v.as_str().map(str::to_owned))
}

/// A config key's number, when it is one.
fn num_of(config: &midori_scene::RawConfig, key: &str) -> Option<f64> {
    config.get(key).and_then(|v| v.as_float())
}

/// A config key's `[x, y, z]`, when it is one.
fn vec3_of(config: &midori_scene::RawConfig, key: &str) -> Option<[f32; 3]> {
    let a = config.get(key)?.as_array()?;
    let n = |i: usize| a.get(i).and_then(|v| v.as_float()).unwrap_or(0.0) as f32;
    Some([n(0), n(1), n(2)])
}

/// A node's `[nodes.transform]` as a matrix, in the order the native renderer
/// composes it (translation * rotation * scale).
pub fn transform_matrix(t: &TransformSpec) -> Mat4 {
    posed_matrix(
        [t.x, t.y, t.z],
        euler_xyz_to_quaternion(t.rotate),
        t.scale,
        &crate::tracks::Pose::STILL,
    )
    .0
}

/// A `[rx, ry, rz]` in radians as a quaternion `x, y, z, w`, in the order the
/// native renderer composes a node's rotation: Bevy's
/// `Quat::from_euler(EulerRot::XYZ, rx, ry, rz)`, which is glam's **intrinsic**
/// (body-fixed) XYZ — the composed rotation `Rx * Ry * Rz`.
///
/// The first cut used the extrinsic product (`Rz * Ry * Rx`), which is three.js's
/// `Euler` default. They agree on any single-axis turn and disagree the moment
/// two axes are non-zero, so a scene with only a Y turn cannot tell them apart —
/// measured: the adversarial seat computed a [0.3, 0.5, 0.7] turn against glam
/// and the two answers differ in x and y (0.2199 / 0.1801 against 0.0521 /
/// 0.2794). The test below compares against glam's expansion for a rotation that
/// is non-zero on all three axes.
pub fn euler_xyz_to_quaternion(r: [f32; 3]) -> [f32; 4] {
    let (cx, sx) = ((r[0] / 2.0).cos(), (r[0] / 2.0).sin());
    let (cy, sy) = ((r[1] / 2.0).cos(), (r[1] / 2.0).sin());
    let (cz, sz) = ((r[2] / 2.0).cos(), (r[2] / 2.0).sin());
    // q = qx * qy * qz (intrinsic, the axes turn with the body). The product is
    // spelled out rather than left to the library: this crate compiles where
    // glam does not, so the formula is the cost of the engine-free closure.
    // The test below asks glam itself rather than a second copy of this text.
    [
        sx * cy * cz + cx * sy * sz,
        cx * sy * cz - sx * cy * sz,
        cx * cy * sz + sx * sy * cz,
        cx * cy * cz - sx * sy * sz,
    ]
}

/// The matrix a node stands at: its own transform, then the parts a pose speaks
/// for. A part the pose names replaces that part, and a part it leaves alone
/// keeps the node's own value — the document's `[nodes.transform]` for a
/// scene node, the file's `translation` / `rotation` / `scale` for a glb node —
/// which is the native renderer's per-axis rule. A `pose.orientation` (an
/// `anim.rotation` answer) replaces the rotation whole.
///
/// One implementation for the two places a transform is composed: a document
/// node's `[nodes.transform]` (`frame`) and a glb node's local transform
/// (`gltf::Local::posed`, i.e. a joint). Two copies of this rule is how a
/// joint and the model it hangs on would start disagreeing.
pub fn posed_matrix(
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
    pose: &crate::tracks::Pose,
) -> crate::math::Mat4 {
    let translation = pose
        .position
        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
        .unwrap_or(translation);
    let rotation = match pose.orientation {
        Some(q) => [q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32],
        None => pose
            .rotate
            .map(|r| euler_xyz_to_quaternion([r[0] as f32, r[1] as f32, r[2] as f32]))
            .unwrap_or(rotation),
    };
    let scale = pose
        .scale
        .map(|s| [s[0] as f32, s[1] as f32, s[2] as f32])
        .unwrap_or(scale);
    crate::math::Mat4::trs(translation, rotation, scale)
}

/// Build the frame from the document and a clock, through four lookups the
/// caller supplies: `pose_of` for where a track puts a node, `morph_of` for
/// the weights of its morph targets, `joints_of` for its skin palette and
/// `model_of` for the glb's own contribution to the model matrix. The anim
/// maths live in `midori-anim-core`; `tracks`, `morph`, `skin` and `clip`
/// answer the lookups from the document's own nodes and the glb it draws.
///
/// `morph_of` answers the **final** length of `Draw::morph` and `joints_of`
/// the final length of `Draw::joints`, because they are the only lookups that
/// know them: both counts come from the glb the model draws, which this
/// function never reads (the renderer has one fetched mesh, and `boot` is
/// where it is in reach). Padding here would need a second source for the same
/// number; `gl::draw_frame` weighs the slots past the morph list with an
/// explicit 0, and uploads the identity at joint 0 for a draw with no palette,
/// so a shorter answer is already safe.
///
/// `model_of` is the glb-side matrix composed AFTER the document's pose — the
/// world transform of the node drawing the mesh in the glb's own node tree
/// (`clip::model_matrix`), which is how a clip that drives a non-joint node
/// reaches `u_model`. `Mat4::IDENTITY` for a skinned mesh (the palette already
/// carries the tree) or a file whose node draws nothing.
///
/// MUT:frame-drops-glb-model — dropping the multiplication reds
/// `a_clip_driven_parent_chain_reaches_the_model_matrix`.
pub fn frame(
    doc: &SceneDocument,
    at: f64,
    pose_of: &dyn Fn(&str) -> crate::tracks::Pose,
    morph_of: &dyn Fn(&str) -> Vec<f32>,
    joints_of: &dyn Fn(&str) -> Vec<Mat4>,
    model_of: &dyn Fn(&str) -> crate::math::Mat4,
) -> Frame {
    let (width, height) = doc
        .window
        .as_ref()
        .map(|w| (w.width.max(1), w.height.max(1)))
        .unwrap_or((640, 400));
    let background = doc
        .window
        .as_ref()
        .and_then(|w| w.background.as_deref())
        .map(|h| {
            let [r, g, b] = srgb_to_linear(h);
            [r, g, b, 1.0]
        })
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);

    let camera = doc.camera.as_ref();
    let eye = camera.map(|c| c.position).unwrap_or([0.0, 0.0, 8.0]);
    let target = camera.map(|c| c.look_at).unwrap_or([0.0; 3]);
    let aspect = width as f32 / height as f32;
    // `CameraSpec` names no near/far. The native renderer's own planes are
    // near 0.05 / far 5000 (midori-engine's camera); these are the values this
    // reader picked, not the same numbers.
    let projection = crate::math::Mat4::perspective(
        camera.map(|c| c.fov).unwrap_or(45.0).to_radians(),
        aspect,
        0.1,
        1000.0,
    )
    .0;
    let view = crate::math::Mat4::look_at(eye, target, [0.0, 1.0, 0.0]).0;

    let mut ambient = [0.0; 3];
    let mut sun = None;
    let mut draws = Vec::new();
    for node in doc.walk() {
        match node.kind.as_str() {
            "light.ambient" => {
                let config = &node.config;
                let [r, g, b] =
                    srgb_to_linear(str_of(config, "color").as_deref().unwrap_or("#ffffff"));
                // `AmbientConfig`'s own field is `intensity`; `brightness` is
                // Bevy's and a document never writes it.
                let intensity = num_of(config, "intensity").unwrap_or(1.0) as f32;
                ambient = [r * intensity, g * intensity, b * intensity];
            }
            "light.directional" => {
                let config = &node.config;
                let [r, g, b] =
                    srgb_to_linear(str_of(config, "color").as_deref().unwrap_or("#ffffff"));
                let intensity = num_of(config, "intensity").unwrap_or(1.0) as f32;
                // The lamp's transform places it; `look_at` (or the origin) is
                // where it points. The direction is from the lamp to that point.
                let t = node.transform.as_ref();
                let position = t.map(|t| [t.x, t.y, t.z]).unwrap_or([2.5, 5.0, 4.0]);
                let look = vec3_of(config, "look_at").unwrap_or([0.0; 3]);
                let d = crate::math::sub(look, position);
                sun = Some(Sun {
                    direction: crate::math::normalize(d),
                    color: [r, g, b],
                    intensity,
                });
            }
            "model.gltf" => {
                let asset = str_of(&node.config, "asset").unwrap_or_default();
                // A track moves the node: each part it speaks for replaces that
                // part of the transform, and a part no track moves keeps what
                // `[nodes.transform]` wrote (the native renderer's per-axis
                // rule). Rotations last: a slerped `anim.rotation` answer
                // replaces whatever the Euler basis (document or axis track)
                // would have written; `trs` takes a unit quaternion, the keys
                // are normalised at parse and `blend_rotations` normalises its
                // answer.
                let transform = node.transform.unwrap_or_default();
                // The document's own pose, then the glb's node tree: the
                // model node hangs the file's scene under itself, so a clip
                // that moved a node of that scene moves the mesh here.
                let model = posed_matrix(
                    [transform.x, transform.y, transform.z],
                    euler_xyz_to_quaternion(transform.rotate),
                    transform.scale,
                    &pose_of(&node.id),
                )
                .mul(&model_of(&node.id))
                .0;
                let morph = morph_of(&node.id);
                let joints = joints_of(&node.id);
                // `ModelConfig` spells the colour `color`; it has no `tint` and
                // no `base_color`, and its own `deny_unknown_fields` would refuse
                // either — so the first cut read a key no document can hold and
                // every model came out the fallback grey.
                let base = str_of(&node.config, "color")
                    .map(|h| {
                        let [r, g, b] = srgb_to_linear(&h);
                        [r, g, b, 1.0]
                    })
                    .unwrap_or([0.8, 0.8, 0.8, 1.0]);
                draws.push(Draw {
                    node_id: node.id.clone(),
                    asset,
                    model,
                    base_color: base,
                    metallic: num_of(&node.config, "metallic").unwrap_or(0.0) as f32,
                    roughness: num_of(&node.config, "roughness").unwrap_or(0.8) as f32,
                    morph,
                    joints,
                });
            }
            _ => {}
        }
    }
    let _ = at;
    Frame {
        width,
        height,
        background,
        view,
        projection,
        eye,
        ambient,
        sun,
        draws,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn no_tracks(_: &str) -> crate::tracks::Pose {
        crate::tracks::Pose::STILL
    }

    fn no_morph(_: &str) -> Vec<f32> {
        Vec::new()
    }

    fn no_joints(_: &str) -> Vec<Mat4> {
        Vec::new()
    }

    fn no_model(_: &str) -> crate::math::Mat4 {
        crate::math::Mat4::IDENTITY
    }

    /// The transform tests: a frame with no skin palette. `frame` takes the
    /// palette lookup too — the skin tests below spell it out, everything here
    /// is about where a node stands.
    fn frame_at(
        doc: &SceneDocument,
        at: f64,
        pose_of: &dyn Fn(&str) -> crate::tracks::Pose,
        morph_of: &dyn Fn(&str) -> Vec<f32>,
    ) -> Frame {
        frame(doc, at, pose_of, morph_of, &no_joints, &no_model)
    }

    /// The repository's morph fixture, with its two targets, as the renderer
    /// would hand them to `morph_of`.
    fn morph_targets() -> Vec<crate::gltf::MorphTarget> {
        crate::gltf::read_mesh(include_bytes!("../../../scenes/anim/morph.glb"))
            .unwrap()
            .morph_targets
    }

    /// The repository's `morph.toml` at `at`, its weights answered by
    /// `morph::Morphs` against the glb's targets.
    fn morph_frame(at: f64) -> Frame {
        let text = std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap();
        let doc = SceneDocument::from_text(&text).unwrap();
        let morphs = crate::morph::Morphs::of(&doc);
        let targets = morph_targets();
        frame_at(&doc, at, &no_tracks, &|node| {
            morphs.weights_at(node, at, &targets)
        })
    }

    #[test]
    fn srgb_black_is_black_and_white_is_white() {
        assert_eq!(srgb_to_linear("#000000"), [0.0, 0.0, 0.0]);
        assert!((srgb_to_linear("#ffffff")[0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn srgb_mid_grey_is_darker_than_half() {
        // 128/255 sRGB is about 0.216 linear: the gamma curve is not a line.
        let [_, g, _] = srgb_to_linear("#808080");
        assert!((g - 0.2158).abs() < 1e-3, "{g}");
    }

    // The native renderer composes a node's rotation with
    // `Quat::from_euler(EulerRot::XYZ, rx, ry, rz)` (midori-plugin's mount).
    // glam's `EulerRot::XYZ` is the INTRINSIC form — the axes turn with the
    // body — so the composed rotation is Rx * Ry * Rz, not Rz * Ry * Rx. The
    // first cut wrote the extrinsic product and agreed with a test that typed
    // the same expansion by hand; this one asks glam itself, for rotations that
    // are non-zero on every axis (a single-axis turn cannot tell the orders
    // apart).
    #[test]
    fn euler_xyz_matches_glams_from_euler() {
        for r in [
            [0.3, 0.5, 0.7],
            [1.0, -0.4, 0.2],
            [0.0, 0.9, 0.0],
            [0.0, 0.0, 0.0],
            [-1.2, 0.7, 2.1],
        ] {
            let want = glam::Quat::from_euler(glam::EulerRot::XYZ, r[0], r[1], r[2]);
            let want = [want.x, want.y, want.z, want.w];
            let got = euler_xyz_to_quaternion(r);
            for (a, b) in got.iter().zip(want.iter()) {
                assert!((a - b).abs() < 1e-6, "for {r:?}: {got:?} against {want:?}");
            }
        }
    }

    #[test]
    fn the_repository_s_morph_scene_builds_one_draw_and_a_sun() {
        let text = std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap();
        let doc = SceneDocument::from_text(&text).unwrap();
        let f = frame_at(&doc, 0.0, &no_tracks, &no_morph);
        assert_eq!(f.width, 640);
        assert_eq!(f.height, 400);
        assert_eq!(f.draws.len(), 1, "one model.gltf");
        assert_eq!(f.draws[0].asset, "morph.glb");
        assert!(f.draws[0].morph.is_empty(), "no lookup, no weights");
        assert!(f.sun.is_some(), "one light.directional");
        let sun = f.sun.as_ref().unwrap();
        // The lamp is at (2.5, 5, 4) looking at the origin: the direction is
        // towards the origin, hence all negative components.
        assert!(
            sun.direction[0] < 0.0 && sun.direction[1] < 0.0 && sun.direction[2] < 0.0,
            "{:?}",
            sun.direction
        );
        assert!((crate::math::dot(sun.direction, sun.direction) - 1.0).abs() < 1e-5);
    }

    // `ModelConfig` spells a model's colour `color`; the first cut read `tint` /
    // `base_color` — keys that config's `deny_unknown_fields` refuses, so no
    // document could ever write them and every model came out the fallback grey.
    // The fix landed without a witness (the seam seat put `tint` back and every
    // test stayed green); this is the witness.
    #[test]
    fn a_model_s_color_is_read_from_the_key_the_document_can_write() {
        let text = concat!(
            "schema = 1\nid = \"tinted\"\n[window]\nwidth = 64\nheight = 64\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\n",
            "asset = \"cube.glb\"\ncolor = \"#ff0000\"\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        let f = frame_at(&doc, 0.0, &no_tracks, &no_morph);
        assert_eq!(f.draws.len(), 1);
        // #ff0000 is sRGB (1, 0, 0); linear keeps the red channel at 1.
        assert_eq!(f.draws[0].base_color, [1.0, 0.0, 0.0, 1.0]);
        // And a model with no `color` is the fallback, not the document's.
        let plain = text.replace("color = \"#ff0000\"\n", "");
        let doc = SceneDocument::from_text(&plain).unwrap();
        let f = frame_at(&doc, 0.0, &no_tracks, &no_morph);
        assert_eq!(f.draws[0].base_color, [0.8, 0.8, 0.8, 1.0]);
    }

    // The draw list has to carry a rotation/scale track into the model matrix,
    // not merely into a `Pose`: a `Pose` that `frame` ignores is the same bug
    // one layer up. This drives `frame` with a rotation track and reads the
    // matrix's basis vectors — a 90-degree turn about y maps +x onto -z.
    #[test]
    fn a_rotation_track_reaches_the_model_matrix() {
        let text = concat!(
            "schema = 1\nid = \"turn\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"t\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\nproperty = \"rotation\"\naxis = \"y\"\nkeys = [[0.0, 0.0]]\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        // Quarter turn about y: +x maps onto -z (column-major: model[2][0] = -1).
        let quarter = std::f64::consts::FRAC_PI_2;
        let f = frame_at(
            &doc,
            0.0,
            &|_| crate::tracks::Pose {
                position: None,
                rotate: Some([0.0, quarter, 0.0]),
                scale: None,
                orientation: None,
            },
            &no_morph,
        );
        let m = f.draws[0].model;
        // The matrix is column-major: column 0 is where +x lands.
        assert!(
            m[0][2] < -0.99,
            "+x lands on -z under a quarter turn: {m:?}"
        );
        assert!(m[0][0].abs() < 0.01, "and not on +x: {m:?}");
    }

    // The same matrix through the quaternion kind: `anim.rotation` is not read
    // axis by axis, it replaces the whole orientation, so the proof is the same
    // quarter turn — read from the document, through `Tracks`, not typed in.
    #[test]
    fn a_quaternion_track_reaches_the_model_matrix() {
        let text = concat!(
            "schema = 1\nid = \"spin\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"t\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.7071068, 0.0, 0.7071068]]\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        let tracks = crate::tracks::Tracks::of(&doc);
        let f = frame_at(&doc, 0.0, &|id| tracks.pose_at(id, 0.0), &no_morph);
        let m = f.draws[0].model;
        // Column-major: column 0 is where +x lands. A quarter turn about y
        // sends +x to -z, the same place the Euler track above sends it.
        assert!(
            m[0][2] < -0.99,
            "+x lands on -z under a quarter turn: {m:?}"
        );
        assert!(m[0][0].abs() < 0.01, "and not on +x: {m:?}");
        // And it lands at unit length: `trs` does not normalise, so the
        // quaternion it is handed has to be unit already. A direction-only
        // assertion let a non-unit answer through (the mutation seat scaled w
        // by +0.5 and every test stayed green).
        let length = (m[0][0] * m[0][0] + m[0][1] * m[0][1] + m[0][2] * m[0][2]).sqrt();
        assert!(
            (length - 1.0).abs() < 1e-5,
            "unit basis column: {length} in {m:?}"
        );
    }

    // A node carries one orientation. When both an Euler-axis track and a
    // quaternion track speak for it (a document the native mount refuses, so
    // this is the shape of the write and not a policy), the slerped answer
    // wins, as the native renderer's "rotations last" write does. Typed in
    // rather than parsed: the point is which answer `frame` takes.
    #[test]
    fn a_quaternion_answer_replaces_the_euler_one() {
        let text = concat!(
            "schema = 1\nid = \"both\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        // Euler: a quarter turn about x. Quaternion: a quarter turn about y.
        let quarter = std::f64::consts::FRAC_PI_2;
        let s = 2.0f64.powf(-0.5);
        let f = frame_at(
            &doc,
            0.0,
            &|_| crate::tracks::Pose {
                position: None,
                rotate: Some([quarter, 0.0, 0.0]),
                scale: None,
                orientation: Some([0.0, s, 0.0, s]),
            },
            &no_morph,
        );
        let m = f.draws[0].model;
        assert!(
            m[0][2] < -0.99,
            "+x lands on -z (the y turn), not on +y: {m:?}"
        );
        assert!(m[0][1].abs() < 0.01, "and not on +y (the x turn): {m:?}");
    }

    // A quaternion track replaces the ORIENTATION only: the node's translation
    // and scale still come from `[nodes.transform]` (and from any translation
    // track), as the native renderer's "rotations last" write does. The
    // adversarial seat measured that dropping either fallback kept every test
    // green.
    // MUT:orientation-drops-scale — `scale.unwrap_or([1.0; 3])` reddens this.
    // MUT:orientation-drops-translation — using the document's translation
    // instead of the tracked one reddens this.
    #[test]
    fn a_quaternion_track_keeps_translation_and_scale() {
        let text = concat!(
            "schema = 1\nid = \"keep\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\n",
            "x = 1.5\ny = 1.4\nz = -2.0\nscale = [2.0, 3.0, 4.0]\n",
            "[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"slide\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 5.0]]\n\n",
            "[[nodes]]\nid = \"spin\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        let tracks = crate::tracks::Tracks::of(&doc);
        let f = frame_at(&doc, 0.0, &|id| tracks.pose_at(id, 0.0), &no_morph);
        let m = f.draws[0].model;
        // Translation: the track moved x to 5; y and z stand where the document put them.
        assert!((m[3][0] - 5.0).abs() < 1e-6, "tracked x: {m:?}");
        assert!((m[3][1] - 1.4).abs() < 1e-5, "document y: {m:?}");
        assert!((m[3][2] - -2.0).abs() < 1e-6, "document z: {m:?}");
        // Scale: the identity orientation keeps the diagonal equal to the document's scale.
        assert!((m[0][0] - 2.0).abs() < 1e-5, "x scale: {m:?}");
        assert!((m[1][1] - 3.0).abs() < 1e-5, "y scale: {m:?}");
        assert!((m[2][2] - 4.0).abs() < 1e-5, "z scale: {m:?}");
    }

    // The same with a SCALE TRACK beside the quaternion track: a quarter turn
    // about y and a y scale of 9. The scale still lands — rotated, so the
    // scaled axis is the column it lands on, not the row it started from — and
    // a `scene::frame` that dropped `pose.scale` whenever an orientation is
    // present would leave the y column at unit length here (the delta review
    // measured exactly that mutation staying green).
    // MUT:orientation-drops-scale-track — `pose.scale` set to `None` when
    // `pose.orientation.is_some()` reddens this.
    #[test]
    fn a_quaternion_track_keeps_a_scale_track() {
        let text = concat!(
            "schema = 1\nid = \"keep-scale-track\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"grow\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\nproperty = \"scale\"\naxis = \"y\"\nkeys = [[0.0, 9.0]]\n\n",
            "[[nodes]]\nid = \"spin\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.7071068, 0.0, 0.7071068]]\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        let tracks = crate::tracks::Tracks::of(&doc);
        let pose = tracks.pose_at("box", 0.0);
        assert!(
            pose.orientation.is_some() && pose.scale.is_some(),
            "{pose:?}"
        );
        let f = frame_at(&doc, 0.0, &|id| tracks.pose_at(id, 0.0), &no_morph);
        let m = f.draws[0].model;
        // Under a quarter turn about y the y axis is unmoved, so the y column is
        // still the y axis, now 9 long; x and z are unscaled.
        let y_len = (m[0][1] * m[0][1] + m[1][1] * m[1][1] + m[2][1] * m[2][1]).sqrt();
        assert!(
            (y_len - 9.0).abs() < 1e-5,
            "y scaled by the track through the turn: {m:?}"
        );
        assert!(
            (m[1][1] - 9.0).abs() < 1e-5 && m[0][1].abs() < 1e-5,
            "y still points up: {m:?}"
        );
        let x_len = (m[0][0] * m[0][0] + m[1][0] * m[1][0] + m[2][0] * m[2][0]).sqrt();
        assert!((x_len - 1.0).abs() < 1e-5, "x unscaled: {m:?}");
    }

    // A quaternion track REPLACES the orientation; it does not multiply the
    // document's Euler rotation. With an identity quaternion track on a node
    // whose document rotation is not zero, the model's basis is the identity —
    // while a `q * euler` composition would still show the tilt.
    // MUT:orientation-multiplies-euler — composing instead of replacing reddens this.
    #[test]
    fn a_quaternion_track_replaces_the_document_rotation() {
        let text = concat!(
            "schema = 1\nid = \"replace\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\n",
            "rotate = [0.6, 0.0, 0.4]\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"spin\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        let tracks = crate::tracks::Tracks::of(&doc);
        let f = frame_at(&doc, 0.0, &|id| tracks.pose_at(id, 0.0), &no_morph);
        let m = f.draws[0].model;
        assert!(
            (m[0][0] - 1.0).abs() < 1e-6,
            "identity basis, not the tilt: {m:?}"
        );
        assert!(
            m[0][1].abs() < 1e-6 && m[0][2].abs() < 1e-6,
            "no tilt left: {m:?}"
        );
        assert!(m[1][1] > 0.99 && m[2][2] > 0.99, "diagonal is 1: {m:?}");
    }

    #[test]
    fn a_scale_track_reaches_the_model_matrix() {
        let text = concat!(
            "schema = 1\nid = \"grow\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"s\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\nproperty = \"scale\"\naxis = \"x\"\nkeys = [[0.0, 1.0]]\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        let f = frame_at(
            &doc,
            0.0,
            &|_| crate::tracks::Pose {
                position: None,
                rotate: None,
                scale: Some([3.0, 2.0, 1.0]),
                orientation: None,
            },
            &no_morph,
        );
        let m = f.draws[0].model;
        assert!((m[0][0] - 3.0).abs() < 1e-6, "x scale in the matrix: {m:?}");
        assert!((m[1][1] - 2.0).abs() < 1e-6, "y scale in the matrix: {m:?}");
        assert!((m[2][2] - 1.0).abs() < 1e-6, "z scale in the matrix: {m:?}");
    }

    // The same through `frame`: a picky difference, but the matrix is where a
    // zero scale actually makes the model vanish.
    #[test]
    fn a_scale_track_on_a_transformless_node_does_not_collapse_the_matrix() {
        let text = concat!(
            "schema = 1\nid = \"collapse\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"s\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\nproperty = \"scale\"\naxis = \"x\"\nkeys = [[0.0, 2.0]]\n",
        );
        let doc = SceneDocument::from_text(text).unwrap();
        let tracks = crate::tracks::Tracks::of(&doc);
        let f = frame_at(&doc, 0.0, &|id| tracks.pose_at(id, 0.0), &no_morph);
        let m = f.draws[0].model;
        assert!((m[0][0] - 2.0).abs() < 1e-6, "x scale: {m:?}");
        assert!(
            (m[1][1] - 1.0).abs() < 1e-6,
            "y must stay 1, not collapse to 0: {m:?}"
        );
        assert!((m[2][2] - 1.0).abs() < 1e-6, "z likewise: {m:?}");
    }

    #[test]
    fn a_track_s_position_replaces_the_model_s_translation() {
        let text = std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap();
        let doc = SceneDocument::from_text(&text).unwrap();
        let f = frame_at(
            &doc,
            0.5,
            &|id| {
                if id == "shape" {
                    crate::tracks::Pose {
                        position: Some([1.0, 2.0, 3.0]),
                        ..crate::tracks::Pose::STILL
                    }
                } else {
                    crate::tracks::Pose::STILL
                }
            },
            &no_morph,
        );
        assert_eq!(f.draws[0].model[3], [1.0, 2.0, 3.0, 1.0]);
    }

    // The draw list carries the morph weights `morph_of` answers, at the
    // clock the frame is built at: the repository's `morph.toml` drives
    // `tall` (slot 0) from 0 to 1 over two seconds, so one second in the draw
    // holds [0.5, 0.0] — half way, on the first slot, and nothing on `wide`.
    // A `frame` that took `morph_of` and dropped it on the floor is the same
    // bug one layer up as a `pose_of` it ignores.
    //
    // MUT:frame-drops-morph — `Draw { morph: Vec::new(), .. }` reds the 1.0s
    // assertion (got an empty list).
    #[test]
    fn a_morph_track_s_weights_reach_the_draw_at_the_frame_s_clock() {
        let start = morph_frame(0.0);
        assert_eq!(start.draws.len(), 1);
        assert_eq!(
            start.draws[0].morph,
            vec![0.0, 0.0],
            "a weight per target at 0s"
        );
        let middle = morph_frame(1.0);
        assert_eq!(middle.draws[0].morph, vec![0.5, 0.0], "half way at 1s");
        assert_eq!(
            morph_frame(2.0).draws[0].morph,
            vec![1.0, 0.0],
            "and all the way at 2s"
        );
        // The lookup is asked for the node's own id, not the first one.
        let text = std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap();
        let doc = SceneDocument::from_text(&text).unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        let f = frame_at(&doc, 0.0, &no_tracks, &|node| {
            asked.borrow_mut().push(node.to_owned());
            vec![0.25]
        });
        assert_eq!(asked.into_inner(), vec!["shape".to_owned()]);
        assert_eq!(
            f.draws[0].morph,
            vec![0.25],
            "and the answer's length is the draw's"
        );
    }

    // The skin palette reaches the draw: `joints_of` is asked once, by the id
    // of the node the model is drawn from, and its answer is what `gl` uploads.
    // A `frame` that took the lookup and dropped it is the same bug one layer
    // up as a `pose_of` it ignores.
    //
    // MUT:frame-drops-joints — `Draw { joints: Vec::new(), .. }` reds the first
    // assertion.
    #[test]
    fn a_skin_palette_reaches_the_draw_from_the_lookup() {
        let text = std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap();
        let doc = SceneDocument::from_text(&text).unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        let idle = crate::math::Mat4::IDENTITY.0;
        let f = frame(
            &doc,
            0.0,
            &no_tracks,
            &no_morph,
            &|node| {
                asked.borrow_mut().push(node.to_owned());
                vec![idle, idle]
            },
            &no_model,
        );
        assert_eq!(
            asked.into_inner(),
            vec!["shape".to_owned()],
            "asked for the node's own id, once"
        );
        assert_eq!(f.draws[0].joints, vec![idle, idle]);
        // A lookup with no palette leaves the draw without one, which is what
        // `gl` turns into the identity at slot 0 for a mesh with no skin.
        assert!(
            frame_at(&doc, 0.0, &no_tracks, &no_morph).draws[0]
                .joints
                .is_empty()
        );
    }
}
