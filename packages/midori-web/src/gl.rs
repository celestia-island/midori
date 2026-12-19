//! The GL calls one frame makes, against whatever draws them.
//!
//! A trait, not `WebGLOps` directly: the renderer's tests drive a recorder
//! that keeps every call, so "the frame linked a program, bound a VAO and
//! drew 36 indices" is a check, not a hope. The WIT platform implements it
//! in `lib.rs`; a unit test implements it in a `Vec`.

#![forbid(unsafe_code)]

/// A GL constant this renderer names, with its WebGL value. The numbers are
/// the registry's (the same ones `tairitsu_vdom::platform::webgl::gl` holds);
/// spelled here so the trait stays free of that crate for the tests.
#[allow(missing_docs)] // each constant is its own name
pub mod consts {
    pub const TRIANGLES: u32 = 0x0004;
    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    pub const STATIC_DRAW: u32 = 0x88E4;
    pub const FLOAT: u32 = 0x1406;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const DEPTH_TEST: u32 = 0x0B71;
    pub const CULL_FACE: u32 = 0x0B44;
    pub const BACK: u32 = 0x0405;
    pub const LESS: u32 = 0x0201;
    pub const COLOR_BUFFER_BIT: u32 = 0x4000;
    pub const DEPTH_BUFFER_BIT: u32 = 0x0100;
    pub const VERTEX_SHADER: u32 = 0x8B31;
    pub const FRAGMENT_SHADER: u32 = 0x8B30;
    pub const COMPILE_STATUS: u32 = 0x8B81;
    pub const LINK_STATUS: u32 = 0x8B82;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// An object the host minted (a shader, a program, a buffer, a VAO, a location).
pub struct Handle(pub u64);

impl Handle {
    /// The host's "no object": the bind ops read it as a detach.
    pub const NONE: Handle = Handle(0);
}

/// The first attribute location a morph delta takes: `a_morph0..3` sit at
/// `MORPH_LOCATION + 0..` `MORPH_LOCATION + MAX_MORPH`, after position (0)
/// and normal (1). `glsl::VERTEX` spells the same numbers in its layout
/// qualifiers, and the glsl tests read this constant to cross-check them —
/// a VAO that bound a delta where the shader reads another one would move
/// the wrong vertices by the right weights.
pub const MORPH_LOCATION: u32 = 2;

/// The attribute location of a skin's four joint indices (`a_joints0`) and of
/// its four weights (`a_weights0`): the two slots right after the morph deltas.
/// A WebGL 2 context guarantees sixteen attribute slots, so 0..=7 leaves eight
/// for the textures, tangents and colours this crate does not read yet.
pub const JOINTS_LOCATION: u32 = MORPH_LOCATION + crate::gltf::MAX_MORPH as u32;
/// The attribute location of a skin's four weights (`a_weights0`).
pub const WEIGHTS_LOCATION: u32 = JOINTS_LOCATION + 1;

/// What the renderer needs from a GL context. One method per WIT op it calls,
/// with the handle types this crate owns.
#[allow(missing_docs)] // one line per WIT op; the trait doc says what each is
pub trait Gl {
    fn shader(&self, kind: u32, source: &str) -> Result<Handle, String>;
    fn program(&self, vertex: Handle, fragment: Handle) -> Result<Handle, String>;
    fn uniform_location(&self, program: Handle, name: &str) -> Option<Handle>;
    fn buffer(&self, target: u32, bytes: &[u8], usage: u32) -> Handle;
    /// Build the VAO: position at 0, normal at 1, each morph delta at
    /// `MORPH_LOCATION + its slot`, the joint indices at `JOINTS_LOCATION` and
    /// the weights at `WEIGHTS_LOCATION` when the mesh carries a skin. A slot
    /// the mesh does not have is left disabled, and GL's default for a
    /// DISABLED attribute is the constant `(0, 0, 0, 1)` for every slot — so
    /// a disabled `a_joints0` reads `(0,0,0,1)` and its `.w` names joint **1**
    /// while a disabled `a_weights0` weighs `.w` at 1. `draw_frame` therefore
    /// uploads the identity in EVERY `u_joints` slot, not just the first: the
    /// slot a skinless draw happens to name is then the identity whatever it
    /// is, and no stale matrix from an earlier draw is reachable.
    fn vertex_array(
        &self,
        positions: Handle,
        normals: Handle,
        indices: Handle,
        morphs: &[Handle],
        skin: Option<(Handle, Handle)>,
    ) -> Handle;
    fn clear(&self, color: [f32; 4]);
    fn use_program(&self, program: Handle);
    fn bind_vertex_array(&self, array: Handle);
    fn uniform_matrix(&self, location: Handle, columns: &[f32; 16]);
    fn uniform_4f(&self, location: Handle, v: [f32; 4]);
    fn uniform_3f(&self, location: Handle, v: [f32; 3]);
    fn uniform_1f(&self, location: Handle, x: f32);
    fn uniform_1i(&self, location: Handle, x: i32);
    fn draw_elements(&self, count: usize, index_type: u32);
    /// The centre pixel, read in the same task as the last draw (the drawing
    /// buffer is not preserved, so this is the only moment a read sees it).
    fn read_center_pixel(&self, width: u32, height: u32) -> [u8; 4];
}

/// A mesh uploaded once and drawn many times.
#[allow(missing_docs)] // a field or variant is its own name
pub struct MeshOnGpu {
    pub vertex_array: Handle,
    pub index_count: usize,
    pub index_type: u32,
    /// How many morph targets the VAO binds: the mesh's first `MAX_MORPH`.
    pub morph_count: usize,
    /// Every buffer the VAO reads: position, normal, indices, then the deltas.
    _buffers: Vec<Handle>,
}

impl MeshOnGpu {
    /// Upload a mesh once: two vertex buffers, one buffer per morph target
    /// (at most `MAX_MORPH`; `read_mesh` refuses more by name, so a longer
    /// list can only be a hand-built `Mesh`, and the shader has no slot for
    /// it), an index buffer, and a VAO binding them.
    pub fn upload(gl: &dyn Gl, mesh: &crate::Mesh) -> MeshOnGpu {
        let positions: Vec<f32> = mesh
            .positions
            .iter()
            .flat_map(|p| p.iter().copied())
            .collect();
        let normals: Vec<f32> = mesh
            .normals
            .iter()
            .flat_map(|p| p.iter().copied())
            .collect();
        let position_bytes: Vec<u8> = positions.iter().flat_map(|f| f.to_ne_bytes()).collect();
        let normal_bytes: Vec<u8> = normals.iter().flat_map(|f| f.to_ne_bytes()).collect();
        let (index_bytes, index_type): (Vec<u8>, u32) =
            if mesh.indices.iter().all(|&i| i <= u16::MAX as u32) {
                (
                    mesh.indices
                        .iter()
                        .flat_map(|i| (*i as u16).to_ne_bytes())
                        .collect(),
                    consts::UNSIGNED_SHORT,
                )
            } else {
                (
                    mesh.indices.iter().flat_map(|i| i.to_ne_bytes()).collect(),
                    consts::UNSIGNED_INT,
                )
            };
        let p = gl.buffer(consts::ARRAY_BUFFER, &position_bytes, consts::STATIC_DRAW);
        let n = gl.buffer(consts::ARRAY_BUFFER, &normal_bytes, consts::STATIC_DRAW);
        let i = gl.buffer(
            consts::ELEMENT_ARRAY_BUFFER,
            &index_bytes,
            consts::STATIC_DRAW,
        );
        // One buffer per target, each the target's POSITION deltas in the
        // base mesh's vertex order (the reader refused any other length).
        let morphs: Vec<Handle> = mesh
            .morph_targets
            .iter()
            .take(crate::gltf::MAX_MORPH)
            .map(|target| {
                let bytes: Vec<u8> = target
                    .positions
                    .iter()
                    .flatten()
                    .flat_map(|f| f.to_ne_bytes())
                    .collect();
                gl.buffer(consts::ARRAY_BUFFER, &bytes, consts::STATIC_DRAW)
            })
            .collect();
        let morph_count = morphs.len();
        // The skin's two vertex buffers, when the mesh carries one. The joint
        // indices are widened to `f32` here: the shader declares `a_joints0` as
        // `vec4` and rounds, because the WIT interface's one vertex-attribute
        // op is the floating-point `vertexAttribPointer` (there is no
        // `vertexAttribIPointer` for an integer attribute), and every index a
        // `u16` can hold is exact in `f32`.
        let skin = if mesh.joints.len() == mesh.weights.len() && !mesh.joints.is_empty() {
            let joint_bytes: Vec<u8> = mesh
                .joints
                .iter()
                .flatten()
                .flat_map(|index| f32::from(*index).to_ne_bytes())
                .collect();
            let weight_bytes: Vec<u8> = mesh
                .weights
                .iter()
                .flatten()
                .flat_map(|weight| weight.to_ne_bytes())
                .collect();
            let joints = gl.buffer(consts::ARRAY_BUFFER, &joint_bytes, consts::STATIC_DRAW);
            let weights = gl.buffer(consts::ARRAY_BUFFER, &weight_bytes, consts::STATIC_DRAW);
            Some((joints, weights))
        } else {
            None
        };
        let vertex_array = gl.vertex_array(p, n, i, &morphs, skin);
        let mut buffers = vec![p, n, i];
        buffers.extend(morphs);
        if let Some((joints, weights)) = skin {
            buffers.push(joints);
            buffers.push(weights);
        }
        MeshOnGpu {
            vertex_array,
            index_count: mesh.indices.len(),
            index_type,
            morph_count,
            _buffers: buffers,
        }
    }
}

/// The one program, with its uniform locations found once.
#[allow(missing_docs)] // a field or variant is its own name
pub struct Program {
    pub handle: Handle,
    pub model: Handle,
    pub view_projection: Handle,
    pub base_color: Handle,
    pub metallic: Handle,
    pub roughness: Handle,
    pub eye: Handle,
    pub ambient: Handle,
    pub sun_direction: Handle,
    pub sun_color: Handle,
    pub sun_intensity: Handle,
    pub has_sun: Handle,
    /// `u_morph[0..MAX_MORPH]`, one location per slot: an array uniform is
    /// addressed element by element in WebGL.
    pub morph: [Handle; crate::gltf::MAX_MORPH],
    /// `u_joints[0..MAX_JOINTS]`, the skin palette, looked up the same way.
    pub joints: [Handle; crate::gltf::MAX_JOINTS],
}

impl Program {
    /// Compile and link the one program, and find its uniform locations.
    pub fn link(gl: &dyn Gl) -> Result<Program, String> {
        let v = gl.shader(consts::VERTEX_SHADER, crate::glsl::VERTEX)?;
        let f = gl.shader(consts::FRAGMENT_SHADER, crate::glsl::FRAGMENT)?;
        let handle = gl.program(v, f)?;
        let at = |name: &str| -> Result<Handle, String> {
            gl.uniform_location(handle, name)
                .ok_or_else(|| format!("the program has no uniform {name}; the shader names it"))
        };
        let mut morph = [Handle::NONE; crate::gltf::MAX_MORPH];
        for (slot, location) in morph.iter_mut().enumerate() {
            *location = at(&format!("u_morph[{slot}]"))?;
        }
        let mut joints = [Handle::NONE; crate::gltf::MAX_JOINTS];
        for (slot, location) in joints.iter_mut().enumerate() {
            *location = at(&format!("u_joints[{slot}]"))?;
        }
        Ok(Program {
            handle,
            model: at("u_model")?,
            view_projection: at("u_view_projection")?,
            base_color: at("u_base_color")?,
            metallic: at("u_metallic")?,
            roughness: at("u_roughness")?,
            eye: at("u_eye")?,
            ambient: at("u_ambient")?,
            sun_direction: at("u_sun_direction")?,
            sun_color: at("u_sun_color")?,
            sun_intensity: at("u_sun_intensity")?,
            has_sun: at("u_has_sun")?,
            morph,
            joints,
        })
    }
}

/// Draw one frame: clear, bind, set the frame's uniforms once, then each draw.
pub fn draw_frame(
    gl: &dyn Gl,
    program: &Program,
    frame: &crate::scene::Frame,
    meshes: &[(&str, &MeshOnGpu)],
) {
    gl.clear(frame.background);
    gl.use_program(program.handle);
    let view_projection = crate::math::Mat4(frame.projection).mul(&crate::math::Mat4(frame.view));
    gl.uniform_matrix(program.view_projection, &view_projection.to_columns());
    gl.uniform_3f(program.eye, frame.eye);
    gl.uniform_3f(program.ambient, frame.ambient);
    match &frame.sun {
        Some(sun) => {
            gl.uniform_1i(program.has_sun, 1);
            gl.uniform_3f(program.sun_direction, sun.direction);
            gl.uniform_3f(program.sun_color, sun.color);
            gl.uniform_1f(program.sun_intensity, sun.intensity);
        }
        None => gl.uniform_1i(program.has_sun, 0),
    }
    for draw in &frame.draws {
        let Some((_, mesh)) = meshes.iter().find(|(asset, _)| *asset == draw.asset) else {
            continue;
        };
        gl.uniform_matrix(program.model, &crate::math::Mat4(draw.model).to_columns());
        gl.uniform_4f(program.base_color, draw.base_color);
        gl.uniform_1f(program.metallic, draw.metallic);
        gl.uniform_1f(program.roughness, draw.roughness);
        gl.bind_vertex_array(mesh.vertex_array);
        // Every draw sets all four morph weights, the ones past the draw's
        // list to an explicit 0. Not for the GL default: the uniform is zero
        // on link, but it is one program for the whole frame, and the
        // uniforms persist from draw to draw — a morph mesh drawn after a
        // plain one would keep the plain one's zeros, but a plain one drawn
        // after a morph mesh would inherit its weights and move by them. A
        // skip "when there is nothing to set" is that bug; four uploads a
        // draw is the price of never writing it.
        for (slot, location) in program.morph.iter().enumerate() {
            gl.uniform_1f(*location, draw.morph.get(slot).copied().unwrap_or(0.0));
        }
        // And every joint slot, the ones past this draw's palette to the
        // identity — for the same reason, one step further: the program is
        // shared by every draw, so a plain mesh drawn after a skinned one would
        // otherwise read the skinned one's joints. A mesh with no skin has
        // `a_joints0` / `a_weights0` disabled, and GL's default for a disabled
        // attribute is `(0,0,0,1)` for EVERY slot — so the joint slot reads
        // (0,0,0,1) and `.w` names joint **1** at weight 1, not joint 0. That
        // is why every slot is uploaded, not only `u_joints[0]`: the identity
        // then covers whichever slot the disabled attribute names, and no
        // stale matrix from an earlier draw is reachable even when a hand-built
        // mesh names a slot its palette has not got.
        for (slot, location) in program.joints.iter().enumerate() {
            let columns = draw
                .joints
                .get(slot)
                .copied()
                .unwrap_or(crate::math::Mat4::IDENTITY.0);
            gl.uniform_matrix(*location, &crate::math::Mat4(columns).to_columns());
        }
        gl.draw_elements(mesh.index_count, mesh.index_type);
    }
}

#[cfg(test)]
/// A `Gl` that records every call as text, for the tests.
pub mod recorder {
    use super::*;

    /// Every call, in order, for a test to read back.
    /// Every call as a line of text, in order.
    #[derive(Debug, Default)]
    pub struct Recorder {
        log: std::cell::RefCell<Vec<String>>,
        next: std::cell::Cell<u64>,
    }

    impl Recorder {
        fn push(&self, line: String) {
            self.log.borrow_mut().push(line);
        }

        fn mint(&self) -> Handle {
            let n = self.next.get();
            self.next.set(n + 1);
            // 0 is `Handle::NONE`, which `program` refuses; mints start at 1.
            Handle(n + 1)
        }

        /// Every call so far, in order.
        pub fn log(&self) -> Vec<String> {
            self.log.borrow().clone()
        }

        /// How many draw calls the log holds.
        pub fn draws(&self) -> usize {
            self.log()
                .iter()
                .filter(|l| l.starts_with("drawElements"))
                .count()
        }
    }

    impl Gl for Recorder {
        fn shader(&self, kind: u32, source: &str) -> Result<Handle, String> {
            if !source.contains("#version 300 es") {
                return Err(format!("shader {kind} has no #version"));
            }
            self.push(format!("shader {kind} {}", source.len()));
            Ok(self.mint())
        }
        fn program(&self, v: Handle, f: Handle) -> Result<Handle, String> {
            if v == Handle::NONE || f == Handle::NONE {
                return Err("a shader handle is none".into());
            }
            self.push(format!("program {v:?} {f:?}"));
            Ok(self.mint())
        }
        fn uniform_location(&self, p: Handle, name: &str) -> Option<Handle> {
            self.push(format!("uniformLocation {p:?} {name}"));
            Some(self.mint())
        }
        fn buffer(&self, target: u32, bytes: &[u8], usage: u32) -> Handle {
            // The length, plus the sum of the SQUARES of the f32s when the
            // bytes are whole floats: a morph buffer that carried the mesh's
            // base positions instead of that target's deltas has the same
            // length and the same plain sum (a symmetric cube sums to zero)
            // but a different sum of squares — which is what the content test
            // watches.
            let squares: f32 = if bytes.len().is_multiple_of(4) {
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_ne_bytes(*c))
                    .map(|v| v * v)
                    .sum()
            } else {
                f32::NAN
            };
            self.push(format!(
                "buffer {target:#x} {} {usage:#x} q={squares:.3}",
                bytes.len()
            ));
            self.mint()
        }
        fn vertex_array(
            &self,
            p: Handle,
            n: Handle,
            i: Handle,
            morphs: &[Handle],
            skin: Option<(Handle, Handle)>,
        ) -> Handle {
            self.push(format!("vertexArray {p:?} {n:?} {i:?}"));
            // One line per morph slot the VAO enables, with its location, so
            // a test can count the slots bound against the shader's four.
            for (slot, buffer) in morphs.iter().enumerate() {
                self.push(format!(
                    "attrib {} {buffer:?}",
                    MORPH_LOCATION as usize + slot
                ));
            }
            // And the skin's two slots, at the numbers the shader spells.
            if let Some((joints, weights)) = skin {
                self.push(format!("attrib {JOINTS_LOCATION} {joints:?}"));
                self.push(format!("attrib {WEIGHTS_LOCATION} {weights:?}"));
            }
            self.mint()
        }
        fn clear(&self, color: [f32; 4]) {
            self.push(format!("clear {color:?}"));
        }
        fn use_program(&self, p: Handle) {
            self.push(format!("useProgram {p:?}"));
        }
        fn bind_vertex_array(&self, a: Handle) {
            self.push(format!("bindVertexArray {a:?}"));
        }
        fn uniform_matrix(&self, l: Handle, c: &[f32; 16]) {
            self.push(format!("uniformMatrix {l:?} {:?}", c));
        }
        fn uniform_4f(&self, l: Handle, v: [f32; 4]) {
            self.push(format!("uniform4f {l:?} {v:?}"));
        }
        fn uniform_3f(&self, l: Handle, v: [f32; 3]) {
            self.push(format!("uniform3f {l:?} {v:?}"));
        }
        fn uniform_1f(&self, l: Handle, x: f32) {
            self.push(format!("uniform1f {l:?} {x}"));
        }
        fn uniform_1i(&self, l: Handle, x: i32) {
            self.push(format!("uniform1i {l:?} {x}"));
        }
        fn read_center_pixel(&self, _width: u32, _height: u32) -> [u8; 4] {
            [0; 4]
        }
        fn draw_elements(&self, count: usize, index_type: u32) {
            self.push(format!("drawElements {count} {index_type:#x}"));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::scene;

    fn frame_of(scene: &str) -> crate::scene::Frame {
        let doc = midori_scene::SceneDocument::from_text(scene).unwrap();
        scene::frame(
            &doc,
            0.0,
            &|_| crate::tracks::Pose::STILL,
            &|_| Vec::new(),
            &|_| Vec::new(),
        )
    }

    /// The mesh of the repository's morph fixture, read by the real reader.
    fn morph_mesh() -> crate::Mesh {
        crate::gltf::read_mesh(include_bytes!("../../../scenes/anim/morph.glb")).unwrap()
    }

    fn lines_starting(r: &recorder::Recorder, prefix: &str) -> Vec<String> {
        r.log()
            .into_iter()
            .filter(|l| l.starts_with(prefix))
            .collect()
    }

    /// Every morph weight the log shows uploaded, in order: the `uniform1f`
    /// lines on the program's four `u_morph` locations, as numbers.
    fn morph_uploads(r: &recorder::Recorder, program: &Program) -> Vec<f32> {
        let morph = |l: &str| {
            program
                .morph
                .iter()
                .any(|h| l.starts_with(&format!("uniform1f {h:?} ")))
        };
        r.log()
            .iter()
            .filter(|l| morph(l))
            .map(|l| l.rsplit(' ').next().unwrap().parse::<f32>().unwrap())
            .collect()
    }

    #[test]
    fn a_shader_with_no_version_is_refused() {
        let r = recorder::Recorder::default();
        assert!(r.shader(consts::VERTEX_SHADER, "void main(){}").is_err());
        assert!(
            r.shader(consts::VERTEX_SHADER, "#version 300 es\nvoid main(){}")
                .is_ok()
        );
    }

    #[test]
    fn a_frame_with_one_model_draws_once_and_sets_the_sun() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let mesh = crate::Mesh {
            positions: vec![[0.0; 3]; 3],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            indices: vec![0, 1, 2],
            morph_targets: vec![],
            joints: vec![],
            weights: vec![],
        };
        let gpu = MeshOnGpu::upload(&r, &mesh);
        let frame = frame_of(&std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap());
        draw_frame(&r, &program, &frame, &[("morph.glb", &gpu)]);
        assert_eq!(r.draws(), 1, "one model, one draw");
        // `has_sun` is set to 1: the handle number is the recorder's business.
        assert!(
            r.log()
                .iter()
                .any(|l| l.starts_with("uniform1i") && l.ends_with(" 1")),
            "has_sun=1: {:?}",
            r.log()
        );
        assert!(
            r.log()
                .iter()
                .any(|l| l.starts_with("drawElements 3 0x1403")),
            "three u16 indices"
        );
    }

    // The view-projection the shader receives is projection * view, in that
    // order: the first cut's recorder logged only the matrix's length, so a
    // mutation that dropped the product, or reversed it, kept every test green
    // (the mutation seat measured both). The expected value here is the crate's
    // own maths applied to the same frame, which is a different path than the
    // one `draw_frame` takes to get there.
    #[test]
    fn the_view_projection_is_projection_times_view() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let frame = frame_of(&std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap());
        draw_frame(&r, &program, &frame, &[]);
        let Some(vp_line) = r.log().into_iter().find(|l| l.starts_with("uniformMatrix")) else {
            panic!("no matrix was set: the frame drew nothing");
        };
        let want = crate::math::Mat4(frame.projection)
            .mul(&crate::math::Mat4(frame.view))
            .to_columns();
        assert!(
            vp_line.ends_with(&format!("{:?}", want)),
            "got {vp_line}; want {want:?}"
        );
    }

    #[test]
    fn a_frame_whose_mesh_was_not_uploaded_draws_nothing() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let frame = frame_of(&std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap());
        draw_frame(&r, &program, &frame, &[]);
        assert_eq!(r.draws(), 0);
        assert!(
            r.log().iter().any(|l| l.starts_with("clear")),
            "but it still cleared"
        );
    }

    // The morph buffer carries the target's DELTA, not the mesh's base
    // positions. Both are the same number of bytes, so a length assertion
    // cannot tell them apart — but the recorder also fingerprints the content
    // (the sum of its f32s), and the fixture's two sums are different numbers:
    // the base corners are ±1 (sum 0) and each target's delta is [0, 1, 0] on
    // every vertex (sum 8 for the fixture's eight corners).
    // MUT:morph-buffer-uploads-positions — uploading `mesh.positions` into the
    // target buffers reds this.
    #[test]
    fn a_morph_buffer_carries_the_target_s_delta_not_the_base_positions() {
        let r = recorder::Recorder::default();
        let mesh = morph_mesh();
        MeshOnGpu::upload(&r, &mesh);
        let buffers = lines_starting(&r, "buffer");
        // position, normal, indices, tall, wide
        assert_eq!(buffers.len(), 5, "{buffers:?}");
        let delta_sum: f32 = mesh.morph_targets[0]
            .positions
            .iter()
            .flatten()
            .map(|v| v * v)
            .sum();
        let base_sum: f32 = mesh.positions.iter().flatten().map(|v| v * v).sum();
        assert!(
            (delta_sum - base_sum).abs() > 1.0,
            "the two sums of squares differ: {delta_sum} vs {base_sum}"
        );
        assert!(
            buffers[3].ends_with(&format!("q={delta_sum:.3}")),
            "the first morph buffer is the delta ({delta_sum}): {}",
            buffers[3]
        );
        assert!(
            buffers[0].ends_with(&format!("q={base_sum:.3}")),
            "and the position buffer is the mesh's positions ({base_sum}): {}",
            buffers[0]
        );
        // And both buffers are the same size, so the length could not have
        // told them apart: only the content did.
        assert_eq!(
            buffers[0].split_whitespace().nth(2),
            buffers[3].split_whitespace().nth(2),
            "same byte count: {:?} vs {:?}",
            buffers[0],
            buffers[3]
        );
    }

    // A mesh whose indices need u32 is uploaded as u32 and drawn with
    // UNSIGNED_INT, while a mesh that fits u16 keeps the narrow buffer — the
    // reader opened 5125 for `scenes/anim/morph.glb`, and this is the half
    // that decides what the GPU reads.
    #[test]
    fn an_index_above_u16_max_is_uploaded_as_u32_and_drawn_with_it() {
        let r = recorder::Recorder::default();
        let mut wide = morph_mesh();
        wide.indices = vec![0, 1, 70_000];
        let gpu = MeshOnGpu::upload(&r, &wide);
        assert_eq!(gpu.index_type, consts::UNSIGNED_INT, "u32 index type");
        assert_eq!(gpu.index_count, 3);
        let buffers = lines_starting(&r, "buffer");
        assert!(
            buffers[2].contains(&format!("{} ", 3 * 4)),
            "three u32 indices are 12 bytes: {}",
            buffers[2]
        );
        // And a mesh that fits stays on the two-byte path.
        let r = recorder::Recorder::default();
        let narrow = morph_mesh();
        assert!(narrow.indices.iter().all(|&i| i <= u16::MAX as u32));
        let gpu = MeshOnGpu::upload(&r, &narrow);
        assert_eq!(gpu.index_type, consts::UNSIGNED_SHORT);
        assert!(
            lines_starting(&r, "buffer")[2].contains(&format!("{} ", narrow.indices.len() * 2)),
            "u16 indices are two bytes each"
        );
    }

    // A mesh with two morph targets uploads a buffer per target and binds one
    // attribute slot per target — two of the shader's four — at the locations
    // `MORPH_LOCATION` onwards, each pointing at that target's own buffer
    // (the fourth and fifth the recorder minted: position, normal, indices,
    // then the two deltas).
    //
    // MUT:upload-skips-target-buffers — `take(0)` on the targets reds the
    // buffer count. MUT:vao-skips-morph-slots — passing `&[]` to
    // `vertex_array` reds the attrib lines.
    #[test]
    fn a_mesh_with_two_targets_uploads_two_buffers_and_binds_two_slots() {
        let r = recorder::Recorder::default();
        let mesh = morph_mesh();
        assert_eq!(mesh.morph_targets.len(), 2, "the fixture has two targets");
        let gpu = MeshOnGpu::upload(&r, &mesh);
        assert_eq!(gpu.morph_count, 2);
        // position, normal, indices, tall, wide: three buffers would be a
        // mesh whose deltas were never uploaded.
        assert_eq!(
            lines_starting(&r, "buffer").len(),
            5,
            "{:?}",
            lines_starting(&r, "buffer")
        );
        assert_eq!(
            lines_starting(&r, "attrib"),
            vec![
                "attrib 2 Handle(4)".to_owned(),
                "attrib 3 Handle(5)".to_owned()
            ],
            "two of the four slots, at 2 and 3, each on its own buffer"
        );
        // The mesh with no target binds none.
        let plain = crate::Mesh {
            morph_targets: vec![],
            ..morph_mesh()
        };
        MeshOnGpu::upload(&r, &plain);
        assert_eq!(
            lines_starting(&r, "attrib").len(),
            2,
            "and still only the two"
        );
    }

    // Every draw sets all four weights, the ones past the draw's list to an
    // explicit 0: the one program persists its uniforms from draw to draw, so
    // a plain mesh drawn after a morph mesh would inherit its weights if the
    // plain draw skipped the upload. Two draws of the same mesh, the first
    // with two weights and the second with none.
    //
    // MUT:draw-skips-zero-morph — iterating `draw.morph` alone (no
    // explicit zeros) reds the second draw's four zeros.
    #[test]
    fn every_draw_sets_all_four_morph_uniforms_even_the_zeros() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let gpu = MeshOnGpu::upload(&r, &morph_mesh());
        // Link looks the four locations up by the names the shader spells.
        for slot in 0..crate::gltf::MAX_MORPH {
            assert!(
                r.log().contains(&format!(
                    "uniformLocation {:?} u_morph[{slot}]",
                    program.handle
                )),
                "u_morph[{slot}] is looked up by name"
            );
        }
        let doc = midori_scene::SceneDocument::from_text(
            &std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap(),
        )
        .unwrap();
        let mut frame = scene::frame(
            &doc,
            1.0,
            &|_| crate::tracks::Pose::STILL,
            &|_| vec![0.5, 0.25],
            &|_| Vec::new(),
        );
        assert_eq!(frame.draws.len(), 1);
        // The same mesh again, with no morph weights at all.
        let plain = crate::scene::Draw {
            morph: vec![],
            ..frame.draws[0].clone()
        };
        frame.draws.push(plain);
        draw_frame(&r, &program, &frame, &[("morph.glb", &gpu)]);
        assert_eq!(r.draws(), 2);
        assert_eq!(
            morph_uploads(&r, &program),
            vec![0.5, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            "four uploads per draw, the unused slots to an explicit 0"
        );
    }

    // A hand-built mesh with more targets than the shader has slots for binds
    // the first `MAX_MORPH`: the reader refuses such a file by name, so this
    // is the boundary of `upload` itself, pinned rather than left to the
    // `take`.
    #[test]
    fn a_mesh_with_more_targets_than_the_shader_binds_only_four() {
        let r = recorder::Recorder::default();
        let delta = crate::gltf::MorphTarget {
            name: None,
            positions: vec![[0.0, 1.0, 0.0]; 3],
            normals: vec![],
        };
        let mesh = crate::Mesh {
            positions: vec![[0.0; 3]; 3],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            indices: vec![0, 1, 2],
            morph_targets: vec![delta; crate::gltf::MAX_MORPH + 2],
            joints: vec![],
            weights: vec![],
        };
        let gpu = MeshOnGpu::upload(&r, &mesh);
        assert_eq!(gpu.morph_count, crate::gltf::MAX_MORPH);
        assert_eq!(lines_starting(&r, "attrib").len(), crate::gltf::MAX_MORPH);
        // position, normal, indices and four deltas — not six.
        assert_eq!(
            lines_starting(&r, "buffer").len(),
            3 + crate::gltf::MAX_MORPH
        );
    }

    /// The mesh of the repository's skin fixture, read by the real reader.
    fn skinned_mesh() -> crate::Mesh {
        crate::gltf::read_glb(include_bytes!("../scenes/skin.glb"))
            .unwrap()
            .mesh
    }

    /// Every matrix the log shows uploaded to the program's joint locations, in
    /// order: one block per draw, a column-major 16 floats each.
    fn joint_uploads(r: &recorder::Recorder, program: &Program) -> Vec<[f32; 16]> {
        let joint = |line: &str| {
            program
                .joints
                .iter()
                .any(|handle| line.starts_with(&format!("uniformMatrix {handle:?} ")))
        };
        r.log()
            .iter()
            .filter(|line| joint(line))
            .map(|line| {
                let open = line.find('[').unwrap();
                let close = line.rfind(']').unwrap();
                let values: Vec<f32> = line[open + 1..close]
                    .split(", ")
                    .map(|value| value.parse::<f32>().unwrap())
                    .collect();
                let mut columns = [0.0f32; 16];
                columns.copy_from_slice(&values);
                columns
            })
            .collect()
    }

    // A skinned mesh uploads two more vertex buffers — the joint indices widened
    // to f32 (the host's one attribute op is the floating-point
    // vertexAttribPointer) and the weights — and the VAO enables them at the
    // locations the shader spells. The joint buffer carries INDICES and not
    // weights: the recorder fingerprints each buffer's sum of squares, and the
    // fixture's two are different numbers (the joint slots are 0, 1, 1 and 1,
    // so 3; the weights are 1, 0.5+0.5, 1 and 1, so 3.5).
    //
    // MUT:upload-skips-skin-buffers — None for the skin reds the attrib lines.
    // MUT:upload-swaps-joints-and-weights — passing (weights, joints) reds the
    // two fingerprints.
    #[test]
    fn a_skinned_mesh_uploads_its_two_buffers_at_locations_six_and_seven() {
        let r = recorder::Recorder::default();
        let mesh = skinned_mesh();
        assert_eq!(mesh.joints.len(), mesh.weights.len(), "one row a vertex");
        assert_eq!(mesh.joints.len(), 4);
        MeshOnGpu::upload(&r, &mesh);
        assert_eq!(
            lines_starting(&r, "attrib"),
            vec![
                format!("attrib {} Handle(4)", JOINTS_LOCATION),
                format!("attrib {} Handle(5)", WEIGHTS_LOCATION),
            ],
            "the two skin slots, each on its own buffer"
        );
        let buffers = lines_starting(&r, "buffer");
        assert_eq!(
            buffers.len(),
            5,
            "position, normal, indices, joints, weights: {buffers:?}"
        );
        let joint_q: f32 = mesh
            .joints
            .iter()
            .flatten()
            .map(|joint| f32::from(*joint) * f32::from(*joint))
            .sum();
        let weight_q: f32 = mesh.weights.iter().flatten().map(|w| w * w).sum();
        assert!(
            (joint_q - 3.0).abs() < 1e-6,
            "the joint fingerprint: {joint_q}"
        );
        assert!((weight_q - 3.5).abs() < 1e-6, "the weight one: {weight_q}");
        assert!(
            buffers[3].ends_with(&format!("q={joint_q:.3}")),
            "the fourth buffer is the joint indices: {}",
            buffers[3]
        );
        assert!(
            buffers[4].ends_with(&format!("q={weight_q:.3}")),
            "the fifth is the weights: {}",
            buffers[4]
        );
        // And a mesh with no skin binds neither slot (it does bind its morph
        // slots, so this is not a VAO that enabled nothing at all).
        let r = recorder::Recorder::default();
        MeshOnGpu::upload(&r, &morph_mesh());
        let attribs = lines_starting(&r, "attrib");
        assert_eq!(attribs.len(), crate::gltf::MAX_MORPH - 2, "{attribs:?}");
        assert!(
            attribs
                .iter()
                .all(|line| !line.contains(&format!("attrib {JOINTS_LOCATION} "))
                    && !line.contains(&format!("attrib {WEIGHTS_LOCATION} "))),
            "the plain mesh binds neither skin slot: {attribs:?}"
        );
    }

    // Every draw uploads the WHOLE u_joints array: the palette it has, and the
    // identity in the slots past it. The one program persists its uniforms from
    // draw to draw, so a skinned draw followed by a plain one would otherwise
    // read the skinned one's joints — and a mesh with no skin has a_joints0 and
    // a_weights0 disabled, which GL fills with `(0,0,0,1)` for both, i.e.
    // joint **1** at weight 1: only a padded tail makes that harmless.
    //
    // MUT:draw-skips-joint-identity — uploading only the palette's own length
    // reds the second block (a plain draw would upload nothing).
    // MUT:draw-palette-not-identity-padded — leaving the tail from the previous
    // draw reds the padded slots.
    #[test]
    fn every_draw_sets_the_whole_palette_and_the_identity_past_it() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let gpu = MeshOnGpu::upload(&r, &skinned_mesh());
        let mut frame = frame_of(&std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap());
        assert_eq!(frame.draws.len(), 1);
        let first = crate::math::Mat4::trs([1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]).0;
        let second = crate::math::Mat4::trs([0.0, 2.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]).0;
        frame.draws[0].joints = vec![first, second];
        // The same frame again with no palette at all.
        frame.draws.push(crate::scene::Draw {
            joints: vec![],
            ..frame.draws[0].clone()
        });
        draw_frame(&r, &program, &frame, &[("morph.glb", &gpu)]);
        assert_eq!(r.draws(), 2);
        let uploads = joint_uploads(&r, &program);
        assert_eq!(
            uploads.len(),
            2 * crate::gltf::MAX_JOINTS,
            "the whole array, on every draw"
        );
        let identity = crate::math::Mat4::IDENTITY.to_columns();
        let (one, two) = uploads.split_at(crate::gltf::MAX_JOINTS);
        assert_eq!(one[0], crate::math::Mat4(first).to_columns());
        assert_eq!(one[1], crate::math::Mat4(second).to_columns());
        assert!(
            one[2..].iter().all(|matrix| *matrix == identity),
            "the slots past the palette are the identity"
        );
        assert!(
            two.iter().all(|matrix| *matrix == identity),
            "a draw with no palette is the identity everywhere"
        );
    }
}
