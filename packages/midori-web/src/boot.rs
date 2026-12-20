#![cfg(target_family = "wasm")]
//! The component's entry: the page calls `tairitsu_component_bootstrap`, and
//! this fetches the scene, uploads its mesh, and draws every frame the browser
//! asks for.
//!
//! The scene (`cube.toml`) and the glb it names are both FETCHED from beside
//! the page through the one shared `resource::ResourceContext`: the
//! context's fetch hook is `tairitsu_web::fetch_bytes` (the WIT
//! `fetch-promise-bytes` / `on-promise-resolved-bytes` pair), and the scene's
//! text is decoded by `String::from_utf8` in `ResourceContext::get_text` — not
//! a lossy decode, so a scene with a bad byte is refused on `data-error`
//! instead of parsed from U+FFFD. The glb stays bytes end to end: a text path
//! would decode every non-UTF-8 byte of it into U+FFFD, silently. The scene is
//! parsed first because it is what says which glb to fetch
//! (`asset::glb_url_of`), and the manifest line that ships the whole
//! `scenes/` directory is in `Cargo.toml` — both are pinned by tests in
//! `asset.rs`, where the host can read them.
//!
//! The context is also where a page's hooks write (`resource-rewrite`,
//! `resource-provide`, `resource-clear`). It is the ONE shared context
//! `resource::shared` hands out, created on first use: a hook installed
//! before `lifecycle.start` creates it, and `run` below takes that same one
//! instead of making a second. The three WIT exports reach it through
//! tairitsu-web's `consumer-resource-hooks` feature (tairitsu #273): the
//! world's `Guest` calls the three C symbols defined below
//! (`tairitsu_component_resource_rewrite`, `..._provide`, `..._clear`), each
//! of which hands its payload slices to `resource::wire_*` so the rule or copy
//! lands on that same context. The consumer contract, the lazy creation and the
//! library-lane ordering (`loadComponent → component.resourceHooks.* →
//! call("start")`) are in `resource`'s docs.

#![deny(unsafe_code)]

use crate::gl::{Gl, MeshMaterial, MeshOnGpu, Program, draw_frame};
use crate::{gltf, host::wit::HostGl, scene};
use std::cell::RefCell;
use std::rc::Rc;
use tairitsu_vdom::platform::DomOps;
use tairitsu_vdom::platform::query::QueryOps;
use tairitsu_vdom::platform::webgl::WebGLOps;

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

struct State {
    gl: HostGl,
    program: Program,
    cube: MeshOnGpu,
    document: midori_scene::SceneDocument,
    /// The document's `anim.track`, `anim.vector` and `anim.rotation` nodes,
    /// parsed once.
    tracks: crate::tracks::Tracks,
    /// The document's `anim.morph` nodes, parsed once.
    morphs: crate::morph::Morphs,
    /// The glb's skin, when it carries one: every frame recomputes the joint
    /// palette from the file's node tree x inverse bind matrices at the clock.
    skinning: crate::skin::Skinning,
    /// The glb's own clip the document asked to play (`animation = "<clip>"`
    /// on its `model.gltf`), resolved once; sampled every frame into the joint
    /// pose the palette takes.
    playback: crate::clip::Playback,
    /// The fetched mesh's morph targets: the names the weights are resolved
    /// against. (The cube has none today; the list is empty.)
    targets: Vec<crate::gltf::MorphTarget>,
    /// The node key of every joint of the fetched skin: the names
    /// `clip::node_poses` asks the document's tracks for. Empty for a file
    /// with no skin.
    joint_keys: std::collections::BTreeSet<String>,
    /// The file's node tree, its drawing node and whether the mesh is skinned:
    /// what `clip::model_matrix` composes for an unskinned draw's `u_model`
    /// (identity when skinned, where the palette carries the tree).
    nodes: Vec<crate::gltf::Node>,
    mesh_node: Option<usize>,
    skinned: bool,
    /// The name the uploaded mesh answers to — the `asset` the document's
    /// `model.gltf` node names. `scene::frame` looks a draw's mesh up by it, so
    /// the name fetched and the name drawn are one string.
    asset: String,
    /// The first animation-frame timestamp, pinned so the scene clock starts at
    /// 0 rather than at the page's age. `None` until the first callback.
    started: std::cell::Cell<Option<f64>>,
    /// Scene seconds, set from the frame timestamp before each draw.
    clock: std::cell::Cell<f64>,
    /// How many frames have been drawn, the first drawn frame being 0. The
    /// number of the frame being drawn is the count before it — the native
    /// windowed lane's rule (`SceneFrame::advance` runs after animation has
    /// read the frame), and what a `clock = "frame"` track reads.
    frames: std::cell::Cell<u32>,
}

/// The boot entry `tairitsu-web`'s `lifecycle.start` calls, by this exact
/// symbol name (it declares it as an `extern "C"`). A symbol name is not a
/// memory operation, so it sits outside the crate's `deny(unsafe_code)`
/// (guarded with `allow`); the `unsafe fn payload` below is the only place
/// that touches raw memory in this file.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn tairitsu_component_bootstrap() {
    let _ = run();
}

// The consumer half of the exported `resource-hooks` interface, reached
// through tairitsu-web's `consumer-resource-hooks` feature (tairitsu #273):
// the world's `Guest` impl calls these three C symbols by their exact names,
// with the canonical-ABI payload already lowered to `(ptr, len)` pairs. A
// missing symbol fails the wasm link, like a missing
// `tairitsu_component_bootstrap`. Each forwards to `resource::wire_*` on the
// shared context — the same one `run` adopts, created by the hook call when it
// runs first.

/// View a canonical-ABI `(ptr, len)` pair as a byte slice.
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes for the duration of the call
/// (tairitsu's consumer contract: every pointer is valid only for the call and
/// must not be retained). `len == 0` is an empty payload whose pointer may be
/// a dangling aligned one, so it is never dereferenced.
#[allow(unsafe_code)]
unsafe fn payload<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        return &[];
    }
    // SAFETY: the caller upholds the pair contract — `ptr` is valid for `len`
    // bytes for the whole call, non-null and aligned as a canonical-ABI
    // buffer. The view is dropped before this function's caller returns and is
    // never stored.
    unsafe { std::slice::from_raw_parts(ptr, len) }
}

/// `tairitsu-browser:full/resource-hooks@0.2.0#resource-rewrite`, by the
/// symbol name tairitsu-web's `consumer-resource-hooks` arm declares: install
/// one URL mirror rule. The payloads are live only for this call;
/// `resource::wire_rewrite` copies what it keeps and drops the whole call
/// silently when either payload is not UTF-8.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn tairitsu_component_resource_rewrite(
    from_ptr: *const u8,
    from_len: usize,
    to_ptr: *const u8,
    to_len: usize,
) {
    // SAFETY: the two `(ptr, len)` pairs are the `string` payloads of one
    // call, valid for reads of their lengths until this function returns and
    // not retained; `payload` does not dereference an empty pair.
    let (from, to) = unsafe { (payload(from_ptr, from_len), payload(to_ptr, to_len)) };
    crate::resource::wire_rewrite(|| Box::new(tairitsu_web::fetch_bytes), from, to);
}

/// `tairitsu-browser:full/resource-hooks@0.2.0#resource-provide`, by the
/// symbol name tairitsu-web's `consumer-resource-hooks` arm declares: store a
/// local copy. The bytes are arbitrary binary (`list<u8>`) and are copied by
/// `resource::wire_provide`; a URL that is not UTF-8 drops the call silently.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn tairitsu_component_resource_provide(
    url_ptr: *const u8,
    url_len: usize,
    bytes_ptr: *const u8,
    bytes_len: usize,
) {
    // SAFETY: the `(ptr, len)` pairs are the `string` and `list<u8>` payloads
    // of one call, valid for reads of their lengths until this function
    // returns and not retained; `payload` does not dereference an empty pair.
    let (url, bytes) = unsafe { (payload(url_ptr, url_len), payload(bytes_ptr, bytes_len)) };
    crate::resource::wire_provide(|| Box::new(tairitsu_web::fetch_bytes), url, bytes);
}

/// `tairitsu-browser:full/resource-hooks@0.2.0#resource-clear`, by the symbol
/// name tairitsu-web's `consumer-resource-hooks` arm declares: drop a URL from
/// the cache and the provided copies. Answers `0` when nothing was removed and
/// non-zero when something was — the C mapping of the WIT `bool`. A URL that
/// is not UTF-8 drops the call and answers `0`.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn tairitsu_component_resource_clear(url_ptr: *const u8, url_len: usize) -> i32 {
    // SAFETY: the `(ptr, len)` pair is the `string` payload of one call, valid
    // for reads of its length until this function returns and not retained;
    // `payload` does not dereference an empty pair.
    let url = unsafe { payload(url_ptr, url_len) };
    let removed = crate::resource::wire_clear(|| Box::new(tairitsu_web::fetch_bytes), url);
    i32::from(removed)
}

fn run() -> Result<(), String> {
    // The canvas first, at a default size: the scene's own `[window]` is not
    // known until the fetch answers; the canvas and the viewport are sized
    // from it then. Two fetches, chained: the scene (text), then the glb
    // (bytes) it names. A failure at either link is published on the element,
    // where the page (and a devtools) can read it — a blank canvas tells the
    // probe nothing about which link broke.
    let gl = HostGl::mount("app", 640, 400)?;
    // The one resource context, with the browser's fetch as its seam: this
    // crate opens no socket itself, and every resource the component loads
    // (the scene text, then the glb bytes) is asked for through this one
    // object. `resource::shared` creates it on first use and keeps it: a page
    // hook installed before `lifecycle.start` created it already, and this
    // call adopts that context with the hook's rule or copy still in place.
    // The shared borrow lets a request answered synchronously (a provided or
    // cached copy) call its callback into the next request without
    // re-borrowing mutably.
    let resources = crate::resource::shared(|| Box::new(tairitsu_web::fetch_bytes));
    let url = crate::asset::SCENE_URL;
    let scene_ctx = Rc::clone(&resources);
    resources.borrow().get_text_shared(
        url,
        Box::new(move |answer| {
            let text = match answer {
                Ok(text) => text,
                Err(error) => {
                    // `get_text` already names the URL when the bytes were
                    // fetched but are not text; a fetch error carries only its
                    // own reason, so the prefix belongs on that one.
                    let problem = if error.starts_with(url) {
                        error
                    } else {
                        format!("fetch {url}: {error}")
                    };
                    publish("error", &problem);
                    return;
                }
            };
            // The document decides which glb to fetch: one component draws one
            // mesh, and the name it is uploaded under is the name the frame's
            // draws are matched by (`asset::glb_url_of` is both lookups). A
            // document it cannot serve that way (a model naming no file, or two
            // models naming different files) is refused here, by name, instead
            // of fetched partly and drawn partly.
            let document = match midori_scene::SceneDocument::from_text(&text) {
                Ok(document) => document,
                Err(error) => {
                    publish("error", &format!("scene: {error}"));
                    return;
                }
            };
            let glb_url = match crate::asset::glb_url_of(&document) {
                Ok(url) => url,
                Err(error) => {
                    publish("error", &error);
                    return;
                }
            };
            let fetch_url = glb_url.clone();
            scene_ctx.borrow().get_shared(
                &fetch_url,
                Box::new(move |answer| {
                    let bytes = match answer {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            publish("error", &format!("fetch {glb_url}: {error}"));
                            return;
                        }
                    };
                    let outcome = ready(gl, &document, &bytes);
                    if let Err(error) = outcome {
                        publish("error", &error);
                    }
                }),
            );
        }),
    );
    Ok(())
}

/// The scene has arrived: upload its mesh, size the canvas and the viewport,
/// draw, loop.
fn ready(gl: HostGl, document: &midori_scene::SceneDocument, glb: &[u8]) -> Result<(), String> {
    let asset = crate::asset::glb_url_of(document)?;
    let program = Program::link(&gl)?;
    let model = gltf::read_glb(glb).map_err(|e| format!("{asset}: {e}"))?;
    // What the document asked to play, resolved before the model is taken
    // apart: a weight or name native refuses is said here, on `data-error`,
    // rather than drawn with the wrong clip. A name the file does not carry is
    // not an error — it plays nothing, as native does.
    let playback = crate::clip::Playback::of(document, &model.animations)?;
    // The mesh and its material: the glb's own textures when its material
    // names them (base colour and emissive on sRGB slots, metallic-roughness,
    // normal and occlusion on linear ones), the per-slot 1×1 fallbacks
    // otherwise. All five are uploaded once; the draw loop binds each to its
    // own unit on every frame. The material's factors ride along: the draw uses
    // them in place of the document's channels when the file carries them (see
    // `gl::draw_frame`).
    let cube = MeshOnGpu::upload(
        &gl,
        &model.mesh,
        &MeshMaterial {
            texture: model.texture.as_ref(),
            base_color_factor: model.base_color_factor,
            metallic_roughness: model.metallic_roughness.as_ref(),
            normal_texture: model.normal_texture.as_ref(),
            occlusion_texture: model.occlusion_texture.as_ref(),
            emissive_texture: model.emissive_texture.as_ref(),
            emissive_factor: model.emissive_factor,
        },
    );
    let joint_keys = crate::clip::joint_keys(model.skin.as_ref());
    let skinning = crate::skin::Skinning::of(model.skin);
    let skinned = !skinning.is_empty();
    let nodes = model.nodes;
    let mesh_node = model.mesh_node;
    let targets = model.mesh.morph_targets;
    let tracks = crate::tracks::Tracks::of(document);
    let morphs = crate::morph::Morphs::of(document);
    // Size the canvas AND the viewport to the scene's window, then draw the
    // first frame now; the frames after it come from `request_animation_frame`.
    // The canvas was mounted at a default size before the scene arrived, and a
    // viewport larger than the drawing buffer clips the frame to its corner.
    // The first frame is scene time 0: no track has moved anything yet, and
    // every morph weight is whatever its track holds at 0.
    let clock = crate::tracks::Clock {
        seconds: 0.0,
        frame: 0.0,
    };
    // The first frame's lookups, in a block of their own: the pose closure
    // borrows the tracks and the joint keys that `STATE` takes by value below.
    let frame = {
        let played = playback.sample(0.0);
        let clip_weights = playback.weights(0.0);
        let pose_of = crate::clip::node_poses(&played, &joint_keys, &tracks, clock);
        let rest = skinning.palette(&pose_of);
        let glb_model = crate::clip::model_matrix(&nodes, mesh_node, skinned, &pose_of);
        scene::frame(
            document,
            0.0,
            &|_| crate::tracks::Pose::STILL,
            &|node| {
                crate::clip::weights_of(
                    clip_weights.as_deref(),
                    morphs.weights_at(node, 0.0, &targets),
                )
            },
            &|_| rest.clone(),
            &|_| glb_model,
        )
    };
    gl.resize(frame.width, frame.height);
    gl.platform()
        .webgl_viewport(gl.context(), 0, 0, frame.width as i32, frame.height as i32);
    gl.platform()
        .webgl_enable(gl.context(), crate::gl::consts::DEPTH_TEST);
    gl.platform()
        .webgl_depth_func(gl.context(), crate::gl::consts::LESS);
    draw_frame(&gl, &program, &frame, &[(asset.as_str(), &cube)]);
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            gl,
            program,
            cube,
            document: document.clone(),
            tracks,
            morphs,
            skinning,
            playback,
            targets,
            joint_keys,
            nodes,
            mesh_node,
            skinned,
            asset,
            started: std::cell::Cell::new(None),
            clock: std::cell::Cell::new(0.0),
            // The frame drawn just above was frame 0.
            frames: std::cell::Cell::new(1),
        })
    });
    schedule_next();
    Ok(())
}

/// Put a fact on the canvas where the page can read it (`data-<name>`).
/// Found by id, not through the state: a fetch that fails never reaches
/// `ready`, and the error is the one message that must land on the page.
fn publish(name: &str, value: &str) {
    use tairitsu_vdom::platform::DomOps;
    use tairitsu_vdom::platform::query::QueryOps;
    let Some(platform) = tairitsu_web::WitPlatform::new().ok() else {
        return;
    };
    if let Some(canvas) = platform.get_element_by_id("midori") {
        platform.set_attribute(&canvas, &format!("data-{name}"), value);
    }
}

/// Draw one frame from the stored state, then ask for the next.
fn draw_now() {
    STATE.with(|s| {
        if let Some(state) = s.borrow().as_ref() {
            let at = state.clock.get();
            let tracks = &state.tracks;
            let morphs = &state.morphs;
            let targets = &state.targets;
            // Two clocks, as the native plugin reads them: elapsed seconds and
            // the number of this frame. The count is taken before the draw, so
            // the first frame the loop draws is frame 1 — one past the native
            // lane, whose first animated read is frame 0: here frame 0 was the
            // still first frame drawn by `ready` (before any track ran), and
            // the loop counts from the frame after it.
            let clock = crate::tracks::Clock {
                seconds: at,
                frame: f64::from(state.frames.get()),
            };
            // The skin palette at this frame: each joint's world transform x
            // its inverse bind matrix, recomputed from the glb's node tree with
            // the joint's pose from the document's tracks and the glb's own clip
            // (the clip's parts win; by the joint's glTF node name — `clip` and
            // `skin` say why).
            let skinning = &state.skinning;
            let played = state.playback.sample(at);
            let clip_weights = state.playback.weights(at);
            // Every node's pose: a joint's is the clip over the document's
            // tracks, and any other glb node's is the clip alone. Both the
            // palette and an unskinned mesh's model matrix read it, so a clip
            // that moves a non-joint parent moves its joint children too.
            let pose_of = crate::clip::node_poses(&played, &state.joint_keys, tracks, clock);
            let frame = scene::frame(
                &state.document,
                at,
                &|node| tracks.pose_at(node, clock),
                &|node| {
                    crate::clip::weights_of(
                        clip_weights.as_deref(),
                        morphs.weights_at(node, clock, targets),
                    )
                },
                &|_| skinning.palette(&pose_of),
                &|_| {
                    crate::clip::model_matrix(
                        &state.nodes,
                        state.mesh_node,
                        state.skinned,
                        &pose_of,
                    )
                },
            );
            draw_frame(
                &state.gl,
                &state.program,
                &frame,
                &[(state.asset.as_str(), &state.cube)],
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
            // The clock the frame was built at.
            state
                .gl
                .platform()
                .set_attribute(&canvas, "data-clock", &format!("{:.3}", at));
            // What the tracks actually read at that clock, for the node that has
            // one. `data-clock` alone proves the clock runs, not that it reaches
            // a curve: routing `position_at` back to `None` (the bug this slice
            // replaced) leaves the clock advancing and the frames counting. This
            // is the number a track answers.
            // How many tracks can move a TRANSLATION, so the page can tell a
            // still scene from one whose translation tracks answered nothing:
            // `data-track` is empty in both cases, and a lane that only reads the
            // attribute would call a broken track green. Not the total: a scene
            // whose only track turns its model carries tracks and no translation.
            state.gl.platform().set_attribute(
                &canvas,
                "data-tracks",
                &state.tracks.translation_tracks().to_string(),
            );
            // How many joints the loaded glb's skin has: 0 for a file with no
            // skin, 2 for the `scenes/cube-skin.toml` fixture. The palette itself
            // is proved by the picture; this is the number a probe reads to tell
            // that the skinned file arrived at all.
            state.gl.platform().set_attribute(
                &canvas,
                "data-joints",
                &state.skinning.len().to_string(),
            );
            // The clip the document asked for, when the file carries it and the
            // weight is above zero: empty in the other cases, which native draws
            // as the bind pose.
            state.gl.platform().set_attribute(
                &canvas,
                "data-clip",
                state.playback.clip_name().unwrap_or_default(),
            );
            // The translation the clip speaks for at this instant, for a probe
            // that wants to see the clip's own answer move (the picture moves
            // with it; `data-joints` proves the skin arrived). Empty when no
            // channel covers a translation.
            let pose = played
                .values()
                .find_map(|pose| pose.position)
                .map(|p| format!("{:.4},{:.4},{:.4}", p[0], p[1], p[2]))
                .unwrap_or_default();
            state
                .gl
                .platform()
                .set_attribute(&canvas, "data-pose", &pose);
            // The base-colour texture the glb carried: `WxH` for a file with one,
            // `none` for the 1×1 white fallback a textureless glb binds. The
            // centre pixel proves the picture; this tells a probe whether the
            // texture arrived at all.
            let texture = if state.cube.texture.fallback {
                "none".to_owned()
            } else {
                format!("{}x{}", state.cube.texture.width, state.cube.texture.height)
            };
            state
                .gl
                .platform()
                .set_attribute(&canvas, "data-texture", &texture);
            // The frame the tracks read, beside the clock: a `clock = "frame"`
            // track answers this number, and a probe that compares the two can
            // tell a frame-clocked scene from a seconds-clocked one.
            state.gl.platform().set_attribute(
                &canvas,
                "data-frame",
                &format!("{}", clock.frame as u32),
            );
            // The state the machine is in, and the weight of every state: what
            // a track's `state` is measured against. Empty and empty when the
            // document has no machine.
            state.gl.platform().set_attribute(
                &canvas,
                "data-state",
                state.tracks.state_at(at).unwrap_or_default(),
            );
            let weights: Vec<String> = state
                .tracks
                .weights_at(at)
                .iter()
                .map(|(name, weight)| format!("{name}:{weight:.3}"))
                .collect();
            state
                .gl
                .platform()
                .set_attribute(&canvas, "data-weights", &weights.join(","));
            let tracked = state
                .tracks
                .tracked_position(clock)
                .map(|xyz| format!("{:.4},{:.4},{:.4}", xyz[0], xyz[1], xyz[2]))
                .unwrap_or_default();
            state
                .gl
                .platform()
                .set_attribute(&canvas, "data-track", &tracked);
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
// animation frame, at the timestamp the browser hands the callback: that is
// the scene clock a track reads (`DOMHighResTimeStamp`, milliseconds since the
// page loaded). The first timestamp is the origin, so the clock starts at 0
// rather than at the page's age.
fn schedule_next() {
    use tairitsu_vdom::platform::timer::TimerOps;
    STATE.with(|s| {
        let gl = s.borrow().as_ref().and_then(|st| st.gl.clone_for_frame());
        if let Some(gl) = gl {
            gl.platform()
                .request_animation_frame(Box::new(move |millis| {
                    STATE.with(|s| {
                        if let Some(state) = s.borrow().as_ref() {
                            let origin = state.started.get().unwrap_or_else(|| {
                                state.started.set(Some(millis));
                                millis
                            });
                            state.clock.set((millis - origin) / 1000.0);
                        }
                    });
                    draw_now();
                    schedule_next();
                }));
        }
    });
}
