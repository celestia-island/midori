//! The `Gl` trait against the real host: every call is one WIT op.
//!
//! This and `boot.rs` are the files that touch `tairitsu-web`: every GL
//! op goes through here, and `boot.rs` takes the fetch and the platform from
//! there directly. Both compile only for `wasm` targets — the rest of the
//! crate is tested on the host with the recorder. The handle is the WIT
//! `object-handle` (a `u64` the
//! host mints); `Handle::NONE` is the host's "no object", which the bind op
//! reads as a detach and every other op refuses by segment.

#![forbid(unsafe_code)]

#[cfg(target_family = "wasm")]
/// The `Gl` trait against the real host: one WIT op per call.
pub mod wit {
    use crate::gl::{
        Gl, Handle, JOINTS_LOCATION, MORPH_LOCATION, UV_LOCATION, WEIGHTS_LOCATION, consts,
    };
    use tairitsu_vdom::platform::DomOps;
    use tairitsu_vdom::platform::query::QueryOps;
    use tairitsu_vdom::platform::webgl::{WebGLContext, WebGLContextKind, WebGLOps};
    use tairitsu_web::WitPlatform;

    /// A `webgl2` context on the canvas the page gives by id.
    pub struct HostGl {
        platform: WitPlatform,
        ctx: WebGLContext,
        canvas: tairitsu_web::WitElement,
    }

    impl HostGl {
        /// A `webgl2` canvas, created here and mounted under `#app` (the page
        /// the packager writes has that one element and no canvas of its own),
        /// at the size given. The scene's `[window]` is applied later by
        /// `resize`, once the fetch has brought the scene in.
        pub fn mount(app_id: &str, width: u32, height: u32) -> Result<HostGl, String> {
            let platform = WitPlatform::new().map_err(|e| format!("platform: {e:?}"))?;
            let app = platform
                .get_element_by_id(app_id)
                .ok_or_else(|| format!("no element #{app_id}"))?;
            let canvas = platform.create_element("canvas");
            platform.set_attribute(&canvas, "width", &width.to_string());
            platform.set_attribute(&canvas, "height", &height.to_string());
            platform.set_attribute(&canvas, "id", "midori");
            platform.append_child(&app, &canvas);
            let ctx = platform
                .webgl_get_context(&canvas, WebGLContextKind::Webgl2)
                .ok_or("the canvas refused a webgl2 context")?;
            Ok(HostGl {
                platform,
                ctx,
                canvas,
            })
        }

        /// Size the canvas to the scene's window. The canvas is mounted at a
        /// default before the scene arrives; a viewport larger than the drawing
        /// buffer clips the frame to its top-left corner, so `[window]` must
        /// reach the canvas too, not only the viewport.
        pub fn resize(&self, width: u32, height: u32) {
            self.platform
                .set_attribute(&self.canvas, "width", &width.to_string());
            self.platform
                .set_attribute(&self.canvas, "height", &height.to_string());
        }

        /// The context every op is issued on.
        pub fn context(&self) -> WebGLContext {
            self.ctx
        }

        /// The platform, for the few boot-time calls that are not GL ops.
        pub fn platform(&self) -> &WitPlatform {
            &self.platform
        }

        /// The same context on a fresh platform handle, for a callback that
        /// outlives the borrow of the state.
        pub fn clone_for_frame(&self) -> Option<HostGl> {
            // `WitPlatform::new` answers `Err` only when the host table is not
            // up; a frame that cannot get a platform is a frame skipped, not a
            // panic in a callback nothing catches.
            WitPlatform::new().ok().map(|platform| HostGl {
                platform,
                ctx: self.ctx,
                canvas: self.canvas,
            })
        }
    }

    impl Gl for HostGl {
        fn shader(&self, kind: u32, source: &str) -> Result<Handle, String> {
            let s = self.platform.webgl_create_shader(self.ctx, kind);
            self.platform.webgl_shader_source(self.ctx, s, source);
            self.platform.webgl_compile_shader(self.ctx, s);
            let ok = self
                .platform
                .webgl_get_shader_parameter(self.ctx, s, consts::COMPILE_STATUS)
                .unwrap_or(false);
            if !ok {
                let log = self
                    .platform
                    .webgl_get_shader_info_log(self.ctx, s)
                    .unwrap_or_default();
                return Err(format!("shader did not compile: {log}"));
            }
            Ok(Handle(s))
        }

        fn program(&self, vertex: Handle, fragment: Handle) -> Result<Handle, String> {
            let p = self.platform.webgl_create_program(self.ctx);
            self.platform.webgl_attach_shader(self.ctx, p, vertex.0);
            self.platform.webgl_attach_shader(self.ctx, p, fragment.0);
            self.platform.webgl_link_program(self.ctx, p);
            let ok = self
                .platform
                .webgl_get_program_parameter(self.ctx, p, consts::LINK_STATUS)
                .unwrap_or(false);
            if !ok {
                let log = self
                    .platform
                    .webgl_get_program_info_log(self.ctx, p)
                    .unwrap_or_default();
                return Err(format!("program did not link: {log}"));
            }
            Ok(Handle(p))
        }

        fn uniform_location(&self, program: Handle, name: &str) -> Option<Handle> {
            self.platform
                .webgl_get_uniform_location(self.ctx, program.0, name)
                .map(Handle)
        }

        fn buffer(&self, target: u32, bytes: &[u8], usage: u32) -> Handle {
            let b = self.platform.webgl_create_buffer(self.ctx);
            self.platform.webgl_bind_buffer(self.ctx, target, b);
            self.platform
                .webgl_buffer_data_u8(self.ctx, target, bytes, usage);
            Handle(b)
        }

        fn vertex_array(
            &self,
            positions: Handle,
            normals: Handle,
            indices: Handle,
            morphs: &[Handle],
            skin: Option<(Handle, Handle)>,
            uv: Option<Handle>,
        ) -> Handle {
            let vao = self.platform.webgl_create_vertex_array(self.ctx);
            self.platform.webgl_bind_vertex_array(self.ctx, vao);
            // a_position = location 0, a_normal = location 1 — the shader
            // spells those in its layout qualifiers, so no lookup by name is
            // needed (and none would work: the program is linked after the VAO
            // is built).
            self.platform
                .webgl_bind_buffer(self.ctx, consts::ARRAY_BUFFER, positions.0);
            self.platform.webgl_enable_vertex_attrib_array(self.ctx, 0);
            self.platform
                .webgl_vertex_attrib_pointer(self.ctx, 0, 3, false, 12, 0);
            self.platform
                .webgl_bind_buffer(self.ctx, consts::ARRAY_BUFFER, normals.0);
            self.platform.webgl_enable_vertex_attrib_array(self.ctx, 1);
            self.platform
                .webgl_vertex_attrib_pointer(self.ctx, 1, 3, false, 12, 0);
            // a_morph0..3 = locations 2..5, one buffer per target the mesh
            // has; a slot it has not stays disabled, and the shader reads the
            // constant attribute there (zero) — `draw_frame` weighs it with
            // an explicit 0 as well.
            for (slot, buffer) in morphs.iter().enumerate() {
                let location = MORPH_LOCATION + slot as u32;
                self.platform
                    .webgl_bind_buffer(self.ctx, consts::ARRAY_BUFFER, buffer.0);
                self.platform
                    .webgl_enable_vertex_attrib_array(self.ctx, location);
                self.platform
                    .webgl_vertex_attrib_pointer(self.ctx, location, 3, false, 12, 0);
            }
            // a_joints0 / a_weights0, four floats each: the joint indices are
            // widened on the upload side, because the one attribute op the WIT
            // interface has is the floating-point `vertexAttribPointer`.
            if let Some((joints, weights)) = skin {
                for (location, buffer) in [(JOINTS_LOCATION, joints), (WEIGHTS_LOCATION, weights)] {
                    self.platform
                        .webgl_bind_buffer(self.ctx, consts::ARRAY_BUFFER, buffer.0);
                    self.platform
                        .webgl_enable_vertex_attrib_array(self.ctx, location);
                    self.platform
                        .webgl_vertex_attrib_pointer(self.ctx, location, 4, false, 16, 0);
                }
            }
            // a_uv0: two floats a vertex. A mesh with no TEXCOORD_0 leaves the
            // slot disabled; GL's default for a disabled attribute is
            // `(0,0,0,1)`, so the coordinate is `(0,0)` — which on the 1×1
            // white fallback is white.
            if let Some(uv) = uv {
                self.platform
                    .webgl_bind_buffer(self.ctx, consts::ARRAY_BUFFER, uv.0);
                self.platform
                    .webgl_enable_vertex_attrib_array(self.ctx, UV_LOCATION);
                self.platform
                    .webgl_vertex_attrib_pointer(self.ctx, UV_LOCATION, 2, false, 8, 0);
            }
            self.platform
                .webgl_bind_buffer(self.ctx, consts::ELEMENT_ARRAY_BUFFER, indices.0);
            self.platform.webgl_bind_vertex_array(self.ctx, 0);
            Handle(vao)
        }

        fn create_texture(&self) -> Handle {
            Handle(self.platform.webgl_create_texture(self.ctx))
        }

        fn active_texture(&self, unit: u32) {
            self.platform.webgl_active_texture(self.ctx, unit);
        }

        fn bind_texture(&self, target: u32, texture: Handle) {
            self.platform
                .webgl_bind_texture(self.ctx, target, texture.0);
        }

        #[allow(clippy::too_many_arguments)]
        fn tex_image_2d(
            &self,
            target: u32,
            level: i32,
            internal_format: i32,
            width: i32,
            height: i32,
            border: i32,
            format: i32,
            kind: u32,
            pixels: &[u8],
        ) {
            self.platform.webgl_tex_image2_d(
                self.ctx,
                target,
                level,
                internal_format,
                width,
                height,
                border,
                format,
                kind,
                pixels,
            );
        }

        fn tex_parameter_i(&self, target: u32, pname: u32, param: i32) {
            self.platform
                .webgl_tex_parameter_i(self.ctx, target, pname, param);
        }

        fn generate_mipmap(&self, target: u32) {
            self.platform.webgl_generate_mipmap(self.ctx, target);
        }

        fn clear(&self, color: [f32; 4]) {
            self.platform
                .webgl_clear_color(self.ctx, color[0], color[1], color[2], color[3]);
            self.platform.webgl_clear(
                self.ctx,
                consts::COLOR_BUFFER_BIT | consts::DEPTH_BUFFER_BIT,
            );
        }

        fn use_program(&self, program: Handle) {
            self.platform.webgl_use_program(self.ctx, program.0);
        }

        fn bind_vertex_array(&self, array: Handle) {
            self.platform.webgl_bind_vertex_array(self.ctx, array.0);
        }

        fn uniform_matrix(&self, location: Handle, columns: &[f32; 16]) {
            self.platform
                .webgl_uniform_matrix_4fv(self.ctx, location.0, false, columns);
        }

        fn uniform_4f(&self, location: Handle, v: [f32; 4]) {
            self.platform
                .webgl_uniform_4f(self.ctx, location.0, v[0], v[1], v[2], v[3]);
        }

        fn uniform_3f(&self, location: Handle, v: [f32; 3]) {
            self.platform
                .webgl_uniform_3f(self.ctx, location.0, v[0], v[1], v[2]);
        }

        fn uniform_1f(&self, location: Handle, x: f32) {
            self.platform.webgl_uniform_1f(self.ctx, location.0, x);
        }

        fn uniform_1i(&self, location: Handle, x: i32) {
            self.platform.webgl_uniform_1i(self.ctx, location.0, x);
        }

        fn read_center_pixel(&self, width: u32, height: u32) -> [u8; 4] {
            let px = self.platform.webgl_read_pixels_rgba_u8(
                self.ctx,
                (width / 2) as i32,
                (height / 2) as i32,
                1,
                1,
            );
            let mut out = [0u8; 4];
            out.copy_from_slice(&px[..4]);
            out
        }

        fn draw_elements(&self, count: usize, index_type: u32) {
            self.platform.webgl_draw_elements(
                self.ctx,
                consts::TRIANGLES,
                count as i32,
                index_type,
                0,
            );
        }
    }
}
