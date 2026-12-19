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

/// What the renderer needs from a GL context. One method per WIT op it calls,
/// with the handle types this crate owns.
#[allow(missing_docs)] // one line per WIT op; the trait doc says what each is
pub trait Gl {
    fn shader(&self, kind: u32, source: &str) -> Result<Handle, String>;
    fn program(&self, vertex: Handle, fragment: Handle) -> Result<Handle, String>;
    fn uniform_location(&self, program: Handle, name: &str) -> Option<Handle>;
    fn buffer(&self, target: u32, bytes: &[u8], usage: u32) -> Handle;
    fn vertex_array(&self, positions: Handle, normals: Handle, indices: Handle) -> Handle;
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
    _buffers: [Handle; 3],
}

impl MeshOnGpu {
    /// Upload a mesh once: two vertex buffers, an index buffer, and a VAO.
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
        let vertex_array = gl.vertex_array(p, n, i);
        MeshOnGpu {
            vertex_array,
            index_count: mesh.indices.len(),
            index_type,
            _buffers: [p, n, i],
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
            self.push(format!("buffer {target:#x} {} {usage:#x}", bytes.len()));
            self.mint()
        }
        fn vertex_array(&self, p: Handle, n: Handle, i: Handle) -> Handle {
            self.push(format!("vertexArray {p:?} {n:?} {i:?}"));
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
        scene::frame(&doc, 0.0, &|_| crate::tracks::Pose::STILL)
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
}
