#![cfg(target_family = "wasm")]
//! The component's entry: the page calls `tairitsu_component_bootstrap`, and
//! this reads the scene it was built with, uploads its mesh, and draws every
//! frame the browser asks for.
//!
//! The scene is FETCHED (`cube.toml`, beside the page) and the glb is compiled
//! in (`include_bytes!`): `tairitsu_web::fetch_text` delivers a body as text,
//! and a TOML is text. A binary asset needs a bytes path the WIT does not yet
//! offer (`on-promise-resolved` carries a `string`); that is the next slice. The
//! scene's URL is `?scene=` when the page names one, else `cube.toml`.

#![deny(unsafe_code)]

use crate::gl::{Gl, MeshOnGpu, Program, draw_frame};
use crate::{gltf, host::wit::HostGl, scene};
use std::cell::RefCell;
use tairitsu_vdom::platform::DomOps;
use tairitsu_vdom::platform::query::QueryOps;
use tairitsu_vdom::platform::webgl::WebGLOps;

/// The scene, beside the page. The packager copies `scenes/cube.toml` into
/// the dist under this name. A page that wants another scene gets one when
/// tairitsu exposes the window's search string (only `get_pathname` is there
/// today); that is a later slice.
const SCENE_URL: &str = "cube.toml";
pub const CUBE_GLB: &[u8] = include_bytes!("../scenes/cube.glb");

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

struct State {
    gl: HostGl,
    program: Program,
    cube: MeshOnGpu,
    document: midori_scene::SceneDocument,
    /// How many frames `draw_now` has drawn; published to the page.
    frames: std::cell::Cell<u32>,
}

/// The boot entry `tairitsu-web`'s `lifecycle.start` calls, by this exact
/// symbol name (it declares it as an `extern "C"`). The one `unsafe` in the
/// crate: a symbol name is not a memory operation, and the crate's
/// `forbid(unsafe_code)` yields to it here and nowhere else.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn tairitsu_component_bootstrap() {
    let _ = run();
}

fn run() -> Result<(), String> {
    // The canvas first, at a default size: the scene's own `[window]` is not
    // known until the fetch answers, and the viewport is set from it then.
    let gl = HostGl::mount("app", 640, 400)?;
    let url = SCENE_URL;
    tairitsu_web::fetch_text(
        url,
        Box::new(move |answer| {
            let _ = match answer {
                Ok(text) => ready(gl, &text),
                Err(error) => Err(format!("fetch {url}: {error}")),
            };
        }),
    );
    Ok(())
}

/// The scene has arrived: parse it, size the viewport, upload, draw, loop.
fn ready(gl: HostGl, text: &str) -> Result<(), String> {
    let document =
        midori_scene::SceneDocument::from_text(text).map_err(|e| format!("scene: {e}"))?;
    let program = Program::link(&gl)?;
    let mesh = gltf::read_mesh(CUBE_GLB).map_err(|e| format!("cube.glb: {e}"))?;
    let cube = MeshOnGpu::upload(&gl, &mesh);
    // Size the viewport to the scene's window and draw the first frame now;
    // the frames after it come from `request_animation_frame`.
    let frame = scene::frame(&document, 0.0, &|_| None);
    gl.platform()
        .webgl_viewport(gl.context(), 0, 0, frame.width as i32, frame.height as i32);
    gl.platform()
        .webgl_enable(gl.context(), crate::gl::consts::DEPTH_TEST);
    gl.platform()
        .webgl_depth_func(gl.context(), crate::gl::consts::LESS);
    draw_frame(&gl, &program, &frame, &[("cube.glb", &cube)]);
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            gl,
            program,
            cube,
            document,
            frames: std::cell::Cell::new(0),
        })
    });
    schedule_next();
    Ok(())
}

// The browser clears a WebGL drawing buffer after it presents (the
// canvas is created with `preserveDrawingBuffer: false`), so a frame
// drawn once and never again reads back as nothing. Draw on every
// animation frame: the scene clock is 0 for now, which makes every
// frame the same frame and the loop cheap; the clock is the next slice.

/// Draw one frame from the stored state, then ask for the next.
fn draw_now() {
    STATE.with(|s| {
        if let Some(state) = s.borrow().as_ref() {
            let frame = scene::frame(&state.document, 0.0, &|_| None);
            draw_frame(
                &state.gl,
                &state.program,
                &frame,
                &[("cube.glb", &state.cube)],
            );
            // Count frames where the page can read them. The drawing buffer is
            // not preserved, so a pixel read after the fact proves nothing about
            // whether the loop is running (measured: with the loop removed the
            // centre still read LIT). This number does.
            state.frames.set(state.frames.get() + 1);
            // The canvas the component mounted; if the page took it away,
            // there is nothing to publish to and the frame still drew.
            let Some(canvas) = state.gl.platform().get_element_by_id("midori") else {
                return;
            };
            state.gl.platform().set_attribute(
                &canvas,
                "data-frames",
                &state.frames.get().to_string(),
            );
            // The pixel, read in the same task as the draw: the drawing buffer
            // is not preserved, so a read from another task (the probe's) sees
            // nothing. The component publishes the centre pixel it just drew.
            let px = state.gl.read_center_pixel(frame.width, frame.height);
            state.gl.platform().set_attribute(
                &canvas,
                "data-center",
                &format!("{},{},{}", px[0], px[1], px[2]),
            );
        }
    });
}

// The browser clears a WebGL drawing buffer after it presents (the
// canvas is created with `preserveDrawingBuffer: false`), so a frame
// drawn once and never again reads back as nothing. Draw on every
// animation frame: the scene clock is 0 for now, which makes every
// frame the same frame and the loop cheap; the clock is the next slice.
fn schedule_next() {
    use tairitsu_vdom::platform::timer::TimerOps;
    STATE.with(|s| {
        let gl = s.borrow().as_ref().and_then(|st| st.gl.clone_for_frame());
        if let Some(gl) = gl {
            gl.platform().request_animation_frame(Box::new(move |_| {
                draw_now();
                schedule_next();
            }));
        }
    });
}
