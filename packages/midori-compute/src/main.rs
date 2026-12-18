//! The M2 probe's binary: asks the GPU a question in tiers, and writes down
//! what it answered.
//!
//! Exit codes: 0 every tier agreed with the CPU / 1 a tier answered differently
//! / 2 nothing came back at all (a machine without a working readback) / 3 the
//! adapter named on the command line was not found.

use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bevy::app::App;
use bevy::prelude::*;
use bevy::render::RenderApp;
use bevy::render::extract_resource::{ExtractResource, ExtractResourcePlugin};
use bevy::render::gpu_readback::{Readback, ReadbackComplete};
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::binding_types::{storage_buffer, uniform_buffer};
use bevy::render::render_resource::{
    BindGroup, BindGroupEntries, BindGroupLayoutDescriptor, BindGroupLayoutEntries,
    BufferInitDescriptor, BufferUsages, CachedComputePipelineId, CachedPipelineState,
    ComputePassDescriptor, ComputePipelineDescriptor, PipelineCache, ShaderStages, ShaderType,
};
use bevy::render::renderer::{RenderAdapterInfo, RenderContext, RenderDevice};
use bevy::render::settings::{RenderCreation, WgpuSettings};
use bevy::render::storage::{GpuShaderBuffer, ShaderBuffer};
use bevy::render::{Render, RenderPlugin, RenderStartup};
use bevy::shader::Shader;
use bevy::window::ExitCondition;
use bevy::winit::WinitPlugin;
use midori_compute::{
    Ask, PassResult, Report, SHADER, Tier, TierResult, WORKGROUP, count_on_cpu, tiers_for,
};

/// The parameters the shader reads: which slice of the sequence it covers.
#[repr(C)]
#[derive(Clone, Copy, Default, ShaderType)]
pub struct Parameters {
    /// How many elements this pass covers.
    pub count: u32,
    /// Where in the sequence they start.
    pub first: u32,
    /// Padding to sixteen bytes, as the shader's struct declares.
    pub pad0: u32,
    /// Padding.
    pub pad1: u32,
}

/// The bytes of the shader's `Parameters`: `count`, `first`, then two padding
/// words, each a little-endian `u32`.
///
/// Written out rather than derived: `ShaderType` has no public `as_bytes` on
/// this Bevy, and the layout is four words in a fixed order — which the test
/// in this file checks against the fields, so a reorder on either side is red.
fn parameters_bytes(count: u32, first: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&first.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

/// The shader's handle, made in the main world and handed to the render world.
#[derive(Resource, ExtractResource, Clone)]
#[extract_app(RenderApp)]
struct ShaderHandle(Handle<Shader>);

/// Where the render app writes the device's name, for the caller to read.
///
/// Read from *inside* the render app: the resources the renderer inserts
/// live there, and reading them from the main world (which the earlier attempt
/// of this probe did, through a method that does not exist) reports nothing
/// on every machine.
#[derive(Resource, Clone, Default)]
struct AdapterSeen(Arc<Mutex<Option<(String, String, String)>>>);

fn record_adapter(info: Option<Res<'_, RenderAdapterInfo>>, seen: Res<AdapterSeen>) {
    let Some(info) = info else {
        return;
    };
    if let Ok(mut slot) = seen.0.lock() {
        *slot = Some((
            info.name.clone(),
            format!("{:?}", info.backend),
            info.driver.clone(),
        ));
    }
}

#[derive(Resource)]
struct CountPipeline {
    layout: BindGroupLayoutDescriptor,
    pipeline: CachedComputePipelineId,
}

/// One bind group per chunk, built the first frame the pipeline is ready.
#[derive(Resource, Default)]
struct ChunkBindGroups(Vec<BindGroup>);

/// The buffer the shader writes to, and where its answer arrives.
#[derive(Resource, ExtractResource, Clone)]
#[extract_app(RenderApp)]
struct Tally {
    /// The buffer every chunk adds into.
    buffer: Handle<ShaderBuffer>,
    seen: Arc<Mutex<Vec<u32>>>,
    /// Wall-clock seconds of each frame in the measured window, in order.
    frame_seconds: Arc<Mutex<Vec<f64>>>,
    ask: Ask,
    /// How many elements one dispatch may cover on this device: the device's
    /// workgroup limit, times the shader's workgroup. Filled in the first time
    /// the dispatch system runs (the device is not known before then); zero
    /// until then, which `chunks` reads as "one chunk of everything".
    chunk: Arc<AtomicU32>,
    /// How many dispatches have been encoded; the caller reads it to know when
    /// the steady state began.
    encoded: Arc<AtomicU32>,
    /// Whether to dispatch every frame (the steady state) or only once (the
    /// first answer).
    every_frame: bool,
    /// How many times per frame the whole ask is dispatched.
    ///
    /// One is the answer. More is how the per-frame floor is separated from
    /// the cost of the work itself: frame time = floor + repeat × dispatch, so
    /// two repeats give both numbers without trusting either alone. The tally
    /// is cleared before each pass, so the count is the same at any repeat —
    /// only the timing changes. Whether the difference is *resolvable* is a
    /// separate question, and one the reports answer with the spread rather
    /// than the median alone.
    repeat: u32,
}

impl Tally {
    /// The chunks an ask is cut into, each no larger than `chunk` elements.
    pub fn chunks(&self) -> Vec<Ask> {
        let chunk = self.chunk.load(std::sync::atomic::Ordering::Relaxed);
        let mut first = self.ask.first;
        let mut left = self.ask.count;
        let mut out = Vec::new();
        while left > 0 {
            let count = if chunk == 0 { left } else { left.min(chunk) };
            out.push(Ask { first, count });
            first += count;
            left -= count;
        }
        if out.is_empty() {
            out.push(self.ask);
        }
        out
    }
}

/// Builds the headless application: no window, no scene — a device and a
/// dispatch, the smallest thing that can answer "does this machine compute,
/// and does it agree".
/// Knobs for the two experiments that decompose the per-frame floor.
///
/// They exist so the floor numbers in the report can be **re-measured** rather
/// than believed: the report's table came from these switches. A run with
/// `no_readback` cannot answer anything (the count is never read back), so its
/// exit code is 2 — honest, and not a correctness run.
#[derive(Debug, Clone, Copy, Default)]
pub struct Switches {
    /// Do not spawn the readback: the frame cost without it.
    pub no_readback: bool,
    /// Leave out `PipelinedRenderingPlugin`: the frame cost without the
    /// render thread handoff.
    pub no_pipelined: bool,
}

fn compute_app(
    adapter: Option<String>,
    seen: Arc<Mutex<Option<(String, String, String)>>>,
    switches: Switches,
) -> App {
    let settings = WgpuSettings {
        adapter_name: adapter,
        ..default()
    };
    let mut app = App::new();
    let windowless = DefaultPlugins
        .set(WindowPlugin {
            primary_window: None,
            primary_cursor_options: None,
            exit_condition: ExitCondition::DontExit,
            close_when_requested: false,
        })
        .set(RenderPlugin {
            render_creation: RenderCreation::Automatic(Box::new(settings)),
            synchronous_pipeline_compilation: true,
            ..default()
        })
        .disable::<WinitPlugin>();
    let windowless = if switches.no_pipelined {
        windowless.disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>()
    } else {
        windowless
    };
    app.add_plugins(windowless)
        .add_plugins(ExtractResourcePlugin::<Tally>::default());
    let handle = {
        let mut shaders = app.world_mut().resource_mut::<Assets<Shader>>();
        shaders.add(Shader::from_wgsl(SHADER, "midori count"))
    };
    app.insert_resource(AdapterSeen(seen));
    // The adapter's record is inserted into *both* worlds when the renderer
    // finishes; the main world is the one this system can read it from with
    // the shared slot in hand, so it runs there.
    app.add_systems(Update, record_adapter);
    let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
        return app;
    };
    // The shader is handed straight to the render world: `RenderStartup` runs
    // before the first extract, so a handle that arrives by extraction is
    // not there yet when the pipeline is queued — and a pipeline that was
    // never queued is a dispatch that never runs (measured: `pipeline=false`
    // on every frame, on every machine).
    render_app.insert_resource(ShaderHandle(handle));
    render_app
        .init_resource::<ChunkBindGroups>()
        .add_systems(RenderStartup, make_pipeline)
        .add_systems(Render, dispatch);
    app
}

fn make_pipeline(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    handle: Option<Res<ShaderHandle>>,
) {
    let Some(handle) = handle else {
        return;
    };
    let layout = BindGroupLayoutDescriptor::new(
        "midori count",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::COMPUTE,
            (
                uniform_buffer::<Parameters>(false),
                storage_buffer::<Vec<u32>>(false),
            ),
        ),
    );
    let pipeline = pipeline_cache.queue_compute_pipeline(ComputePipelineDescriptor {
        label: Some("midori count".into()),
        layout: vec![layout.clone()],
        shader: handle.0.clone(),
        ..default()
    });
    commands.insert_resource(CountPipeline { layout, pipeline });
}

fn tally_buffer() -> ShaderBuffer {
    let mut buffer = ShaderBuffer::from(vec![0u32]);
    buffer.buffer_usage |= BufferUsages::COPY_SRC | BufferUsages::STORAGE;
    buffer
}

fn collect(event: On<ReadbackComplete>, tally: Res<Tally>) {
    let data: Vec<u32> = event.to_shader_type();
    if let Ok(mut seen) = tally.seen.lock() {
        seen.push(data.first().copied().unwrap_or(0));
    }
}

/// Dispatches the pass, in as many chunks as the device allows, every frame
/// once the pipeline is ready.
///
/// One dispatch is bounded: a device accepts at most
/// `max_compute_workgroups_per_dimension` workgroups in one call, and an ask
/// past that is refused by validation — silently, as far as the tally can
/// tell, since nothing runs and the buffer keeps whatever it held. The 5880
/// Ada and llvmpipe both refuse at the same bound (65,535 × 64 elements), so
/// this is a fact about dispatches, not about a tier; the probe cuts the ask
/// into chunks of that size and dispatches each, and the report records the
/// bound it found.
#[allow(
    clippy::too_many_arguments,
    reason = "a Bevy system's resources are its parameters"
)]
fn dispatch(
    render_context: Option<RenderContext>,
    pipeline_cache: Option<Res<PipelineCache>>,
    pipeline: Option<Res<CountPipeline>>,
    render_device: Option<Res<RenderDevice>>,
    tally: Option<Res<Tally>>,
    buffers: Option<Res<RenderAssets<GpuShaderBuffer>>>,
    mut groups: ResMut<ChunkBindGroups>,
    mut dispatched: Local<bool>,
) {
    // A missing resource is a system that silently does not run in Bevy;
    // saying which one is missing is what makes that visible.
    let present = (
        render_context.is_some(),
        pipeline_cache.is_some(),
        pipeline.is_some(),
        render_device.is_some(),
        tally.is_some(),
        buffers.is_some(),
    );
    let (
        Some(mut render_context),
        Some(pipeline_cache),
        Some(pipeline),
        Some(render_device),
        Some(tally),
        Some(buffers),
    ) = (
        render_context,
        pipeline_cache,
        pipeline,
        render_device,
        tally,
        buffers,
    )
    else {
        eprintln!(
            "midori-compute: dispatch skipped (ctx={} cache={} pipeline={} device={} tally={} buffers={})",
            present.0, present.1, present.2, present.3, present.4, present.5
        );
        return;
    };
    if *dispatched && !tally.every_frame {
        return;
    }
    let Some(ready) = pipeline_cache.get_compute_pipeline(pipeline.pipeline) else {
        // The state of a pipeline that is not ready is the only place a shader
        // or validation error is written down: without this a broken pipeline
        // is indistinguishable from a dispatch that computed zero.
        match pipeline_cache.get_compute_pipeline_state(pipeline.pipeline) {
            CachedPipelineState::Queued => eprintln!("midori-compute: the pipeline is queued"),
            CachedPipelineState::Creating(_) => {
                eprintln!("midori-compute: the pipeline is being created")
            }
            CachedPipelineState::Err(error) => {
                eprintln!("midori-compute: the pipeline failed: {error:?}")
            }
            other => eprintln!("midori-compute: the pipeline is {other:?}"),
        }
        return;
    };
    let Some(buffer) = buffers.get(&tally.buffer) else {
        return;
    };
    if tally.chunk.load(std::sync::atomic::Ordering::Relaxed) == 0 {
        let per_dimension = render_device
            .limits()
            .max_compute_workgroups_per_dimension
            .max(1);
        tally.chunk.store(
            per_dimension * WORKGROUP,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    let chunks = tally.chunks();
    // One bind group per chunk, built the first frame the pipeline is ready
    // and kept for the frames after. Each chunk's uniform is its own small
    // buffer written from the CPU at creation: the shader reads `first` and
    // `count` from it, so a chunk starting at four million counts from there.
    if groups.0.len() != chunks.len() {
        groups.0 = chunks
            .iter()
            .map(|chunk| {
                // The shader's struct is four `u32`s in this order, little-endian, which
                // `parameters_bytes` lays out and a unit test pins to the
                // fields' order.
                let contents = parameters_bytes(chunk.count, chunk.first);
                let uniform = render_device.create_buffer_with_data(&BufferInitDescriptor {
                    label: Some("midori chunk"),
                    contents: contents.as_slice(),
                    usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                });
                render_device.create_bind_group(
                    None,
                    &pipeline_cache.get_bind_group_layout(&pipeline.layout),
                    &BindGroupEntries::sequential((
                        uniform.as_entire_buffer_binding(),
                        buffer.buffer.as_entire_buffer_binding(),
                    )),
                )
            })
            .collect();
    }
    // The shader *adds* to the tally, so a second dispatch on the same buffer
    // would report the sum. Every pass clears it first: one buffer clear of
    // four bytes. With `repeat > 1` this is what keeps the answer the same
    // number at any repeat — the timing changes, the count does not.
    for _ in 0..tally.repeat.max(1) {
        render_context
            .command_encoder()
            .clear_buffer(&buffer.buffer, 0, Some(4));
        let mut pass =
            render_context
                .command_encoder()
                .begin_compute_pass(&ComputePassDescriptor {
                    label: Some("midori count"),
                    ..default()
                });
        pass.set_pipeline(ready);
        for (chunk, bind_group) in chunks.iter().zip(groups.0.iter()) {
            pass.set_bind_group(0, bind_group, &[]);
            pass.dispatch_workgroups(chunk.count.div_ceil(WORKGROUP).max(1), 1, 1);
        }
    }
    *dispatched = true;
    tally
        .encoded
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Runs one pass in an application of its own and returns what the GPU said.
///
/// One pass per application on purpose: the tally is a buffer the shader *adds
/// to*, so two passes sharing a buffer would report the sum of both. The
/// dispatch runs once, the first frame the pipeline is ready; the readback is
/// read every frame after, and the *last* one is the answer — the readback of
/// a fresh buffer fires before the dispatch has run, so "the first answer" is
/// the buffer's zero, not the GPU's count.
///
/// # What the earlier attempt got wrong
///
/// The first version of this probe reported "nothing came back" on every
/// machine and blamed the software rasteriser's readback. The readback was
/// fine. The shader's handle reached the render world by *extraction*, which
/// first runs *after* `RenderStartup` — so `RenderStartup` saw no handle,
/// queued no pipeline, and every dispatch returned before encoding anything.
/// A system whose resource is missing does not run and says nothing in Bevy;
/// the probe now prints which one it was missing, so that silence cannot be
/// mistaken for a GPU's answer again.
/// What one pass produced: the answer, the device, and how long the steady
/// state took.
#[derive(Debug, Clone)]
pub struct PassRun {
    /// The GPU's count, `None` when no readback ever came back.
    pub gpu: Option<u32>,
    /// The adapter and backend, when the renderer named them.
    pub adapter: Option<(String, String)>,
    /// Seconds the measured frames took, wall clock, dispatch to readback.
    pub seconds: f64,
    /// How many frames were measured.
    pub measured: u32,
    /// The first readback's value (the buffer before any dispatch ran).
    pub first_readback: Option<u32>,
    /// Per measured frame: the readback's value that frame, and the frame's
    /// seconds. The two are the same length or the readback fired late — the
    /// CSV writer pairs them by index and says so when they differ.
    pub per_frame: Vec<(Option<u32>, f64)>,
}

fn run_pass(
    ask: Ask,
    frames: u32,
    adapter: Option<String>,
    repeat: u32,
    switches: Switches,
) -> PassRun {
    let seen_adapter = Arc::new(Mutex::new(None));
    let mut app = compute_app(adapter, Arc::clone(&seen_adapter), switches);
    let tally = {
        let mut buffers = app.world_mut().resource_mut::<Assets<ShaderBuffer>>();
        Tally {
            buffer: buffers.add(tally_buffer()),
            seen: Arc::new(Mutex::new(Vec::new())),
            frame_seconds: Arc::new(Mutex::new(Vec::new())),
            ask,
            chunk: Arc::new(AtomicU32::new(0)),
            encoded: Arc::new(AtomicU32::new(0)),
            every_frame: true,
            repeat,
        }
    };
    let seen = Arc::clone(&tally.seen);
    let frame_seconds = Arc::clone(&tally.frame_seconds);
    let encoded = Arc::clone(&tally.encoded);
    app.insert_resource(tally.clone());
    app.finish();
    app.cleanup();
    if !switches.no_readback {
        let mut commands = app.world_mut().commands();
        commands
            .spawn(Readback::buffer(tally.buffer.clone()))
            .observe(collect);
    }
    // Warm up until the pipeline is ready and the answer has come back once
    // with the GPU's count in it: before that, every frame measures the
    // compiler, not the GPU.
    let mut warm = 0u32;
    loop {
        app.update();
        warm += 1;
        let first = seen.lock().ok().and_then(|seen| seen.last().copied());
        if first.is_some_and(|value| value > 0) || warm >= frames.max(60) {
            break;
        }
    }
    let first_readback = seen.lock().ok().and_then(|seen| seen.first().copied());
    let before = encoded.load(std::sync::atomic::Ordering::Relaxed);
    let readbacks_before = seen.lock().map(|seen| seen.len()).unwrap_or(0);
    let started = Instant::now();
    for _ in 0..frames {
        let frame_started = Instant::now();
        app.update();
        if let Ok(mut times) = frame_seconds.lock() {
            times.push(frame_started.elapsed().as_secs_f64());
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    // Pair each measured frame with the readback that came back in it. The
    // readback of frame N lands during frame N (the copy is submitted in the
    // same `render_system` as the dispatch), so the indices line up; if a
    // readback ever fires late the shorter list is padded with `None`, which
    // the CSV shows as an empty value rather than a wrong one.
    let all_readbacks = seen.lock().map(|seen| seen.clone()).unwrap_or_default();
    let measured_readbacks = all_readbacks
        .iter()
        .skip(readbacks_before)
        .copied()
        .collect::<Vec<_>>();
    let times = frame_seconds.lock().map(|t| t.clone()).unwrap_or_default();
    let per_frame = times
        .iter()
        .enumerate()
        .map(|(index, seconds)| (measured_readbacks.get(index).copied(), *seconds))
        .collect();
    let status = seen_adapter
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .map(|(name, backend, _driver)| (name, backend));
    let answers = seen.lock().map(|seen| seen.clone()).unwrap_or_default();
    let value = answers.last().copied();
    // The dispatches are counted on the render thread and the window is
    // measured on the main one, so a counter read after the last `update()`
    // can include a dispatch that landed after the window closed (measured:
    // 21 for 20 frames, once). The window is the frames the caller asked for;
    // `encoded` is only what tells the warm-up loop when to stop.
    let measured = frames;
    let _ = before;
    PassRun {
        gpu: value,
        adapter: status,
        seconds,
        measured,
        first_readback,
        per_frame,
    }
}

fn main() -> std::process::ExitCode {
    let mut elements: u32 = 100_000;
    let mut frames: u32 = 30;
    let mut repeat: u32 = 1;
    let mut switches = Switches::default();
    let mut adapter: Option<String> = None;
    let mut out: Option<std::path::PathBuf> = None;
    let mut csv: Option<std::path::PathBuf> = None;
    // `--repeat 0` behaves as 1 (the `.max(1)` in the dispatch loop), and the
    // JSON records the effective value: a report that says what it did not do
    // is worse than one that is silent.
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--elements" => elements = args.next().and_then(|v| v.parse().ok()).unwrap_or(elements),
            "--frames" => frames = args.next().and_then(|v| v.parse().ok()).unwrap_or(frames),
            "--repeat" => repeat = args.next().and_then(|v| v.parse().ok()).unwrap_or(repeat),
            "--adapter" => adapter = args.next(),
            "--no-readback" => switches.no_readback = true,
            "--no-pipelined" => switches.no_pipelined = true,
            "--out" => out = args.next().map(std::path::PathBuf::from),
            "--csv" => csv = args.next().map(std::path::PathBuf::from),
            other => {
                eprintln!("midori-compute: unknown argument {other:?}");
                return std::process::ExitCode::from(3);
            }
        }
    }
    if elements == 0 {
        eprintln!("midori-compute: --elements 0 asks the GPU to count nothing; that is not a run");
        return std::process::ExitCode::from(3);
    }
    if frames == 0 {
        eprintln!("midori-compute: --frames 0 measures nothing; that is not a run");
        return std::process::ExitCode::from(3);
    }
    let started = Instant::now();
    let mut tiers = Vec::new();
    let (mut adapter_name, mut backend) = ("no adapter".to_owned(), "none".to_owned());
    for tier in tiers_for(elements) {
        tiers.push(run_tier(
            &tier,
            frames,
            &adapter,
            repeat,
            switches,
            &mut adapter_name,
            &mut backend,
        ));
    }
    let report = Report {
        adapter: adapter_name,
        backend,
        repeat: repeat.max(1),
        tiers,
    };
    let json = report.to_json();
    let text = serde_json::to_string_pretty(&json).unwrap_or_else(|_| "{}".to_owned());
    match &out {
        Some(path) => {
            if let Err(error) = std::fs::write(path, format!("{text}\n")) {
                eprintln!(
                    "midori-compute: could not write {}: {error}",
                    path.display()
                );
                return std::process::ExitCode::from(3);
            }
        }
        None => println!("{text}"),
    }
    if let Some(path) = &csv
        && let Err(error) = std::fs::write(path, report.to_csv())
    {
        eprintln!(
            "midori-compute: could not write {}: {error}",
            path.display()
        );
        return std::process::ExitCode::from(3);
    }
    let any = report.any_answered();
    let clean = report.clean();
    for tier in &report.tiers {
        let rate = tier
            .per_second()
            .map(|rate| format!("{rate:.0} el/s"))
            .unwrap_or_else(|| "unmeasured".to_owned());
        eprintln!(
            "midori-compute: {:<8} elements {:>7}  gpu {:>8}  cpu {:>8}  {:<11} {:>16}",
            tier.name,
            tier.elements(),
            tier.gpu_total()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "none".into()),
            tier.cpu_total(),
            if tier.agrees() {
                "agrees"
            } else if tier.answered() {
                "DISAGREES"
            } else {
                "silent"
            },
            rate,
        );
    }
    eprintln!(
        "midori-compute: {} on {}; {} in {:.1}s",
        report.adapter,
        report.backend,
        if clean {
            "clean"
        } else if any {
            "DIRTY"
        } else {
            "nothing came back"
        },
        started.elapsed().as_secs_f64(),
    );
    if clean {
        std::process::ExitCode::SUCCESS
    } else if any {
        std::process::ExitCode::from(1)
    } else {
        std::process::ExitCode::from(2)
    }
}

fn run_tier(
    tier: &Tier,
    frames: u32,
    adapter: &Option<String>,
    repeat: u32,
    switches: Switches,
    adapter_name: &mut String,
    backend: &mut String,
) -> TierResult {
    let mut passes = Vec::new();
    for ask in &tier.passes {
        let run = run_pass(*ask, frames, adapter.clone(), repeat, switches);
        if let Some((name, which)) = run.adapter {
            *adapter_name = name;
            *backend = which;
        }
        passes.push(PassResult {
            ask: *ask,
            gpu: run.gpu,
            cpu: count_on_cpu(ask.first, ask.count),
            seconds: run.seconds,
            measured: run.measured,
            per_frame: run.per_frame,
        });
    }
    TierResult {
        name: tier.name,
        passes,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;

    #[test]
    fn the_uniform_is_count_then_first_then_two_zero_words_little_endian() {
        // The shader declares `count, first, _pad0, _pad1` as four `u32`. If
        // this order and that one ever disagree, every chunk counts the wrong
        // range and agrees with nothing — so the layout is pinned here.
        let bytes = parameters_bytes(0x0102_0304, 0x0506_0708);
        assert_eq!(bytes.len(), 16, "four u32s");
        assert_eq!(&bytes[0..4], &0x0102_0304u32.to_le_bytes(), "count first");
        assert_eq!(&bytes[4..8], &0x0506_0708u32.to_le_bytes(), "then first");
        assert_eq!(&bytes[8..16], &[0u8; 8], "then two zero words");
    }

    #[test]
    fn chunks_cover_the_ask_exactly_once_at_the_devices_bound() {
        let tally = |count: u32, chunk: u32| Tally {
            buffer: Handle::default(),
            seen: Arc::new(Mutex::new(Vec::new())),
            frame_seconds: Arc::new(Mutex::new(Vec::new())),
            ask: Ask { first: 100, count },
            chunk: Arc::new(AtomicU32::new(chunk)),
            encoded: Arc::new(AtomicU32::new(0)),
            every_frame: true,
            repeat: 1,
        };
        // Under the bound: one chunk, the whole ask.
        let small = tally(1_000, 4_194_240).chunks();
        assert_eq!(
            small,
            vec![Ask {
                first: 100,
                count: 1_000
            }]
        );
        // Over the bound: contiguous chunks that add up, none over the bound.
        let big = tally(10_000_000, 4_194_240).chunks();
        assert_eq!(big.iter().map(|c| c.count).sum::<u32>(), 10_000_000);
        assert!(big.iter().all(|c| c.count <= 4_194_240));
        assert_eq!(big[0].first, 100);
        assert_eq!(
            big[1].first,
            100 + big[0].count,
            "second chunk starts where the first ended"
        );
        assert_eq!(big.len(), 3, "10M over ~4.19M is three chunks");
        // The bound unknown (zero before the device is read): one chunk of all.
        let unknown = tally(10_000_000, 0).chunks();
        assert_eq!(
            unknown,
            vec![Ask {
                first: 100,
                count: 10_000_000
            }]
        );
    }
}
