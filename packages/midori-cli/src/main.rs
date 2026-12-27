//! The `midori` executable: argument parsing and exit codes. Everything it
//! does lives in the library next door, where it can be tested.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::{Parser, Subcommand};
use midori_cli::{
    CliError, EXIT_ISSUES, EXIT_TOOL, ScreenshotRequest, Serving, Status, build_app_in,
    build_app_serving_in, check_still_path, ensure_parent_dir, headless_app, list_plugins,
    live_scene, load_scene, official_plugins, refuse_if_issues_in, run_headless, spawn_http,
    spawn_stdio, spawn_watch, validate_in,
};

/// Scenes described in configuration files, interpreted by plugins, rendered
/// with Bevy.
#[derive(Parser)]
#[command(name = "midori", version, about, propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check a scene without opening a window, then print it.
    Validate {
        /// The scene document to check.
        scene: PathBuf,
    },
    /// List the official plugins and the scene node kinds they interpret.
    Plugins,
    /// Measure video against the audio clock and print the per-frame report.
    ///
    /// No window and no sound card: this is the arithmetic the engine will use
    /// with a device, run over a simulated machine so the numbers can be
    /// checked anywhere.
    Timebase {
        /// How long the run lasts, in seconds.
        #[arg(long, default_value_t = 30.0, value_name = "SECONDS")]
        seconds: f64,
        /// The frame rate the video is paced at.
        #[arg(long, default_value_t = 30.0, value_name = "HZ")]
        fps: f64,
        /// The audio rate the clock runs at.
        #[arg(long, default_value_t = 48_000, value_name = "HZ")]
        sample_rate: u32,
        /// How late (or early) frames arrive: a burst, to give the pacer
        /// something to correct.
        #[arg(long, default_value_t = 0.0, value_name = "SECONDS")]
        jitter: f64,
        /// Print the worst frames as a table rather than only the summary.
        #[arg(long)]
        verbose: bool,
    },
    /// Render a still with no window, and save it as a PNG.
    ///
    /// The windowed `run --screenshot` needs a display server because a window
    /// does. This needs neither: the camera draws into a texture and the pixels
    /// come back through the renderer's own screenshot path, so the same scene,
    /// on the same machine, renders with nothing listening for a keyboard.
    Render {
        /// The scene document to render.
        scene: PathBuf,
        /// Where the PNG goes.
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
        /// Not before this many frames.
        #[arg(long, default_value_t = 0, value_name = "N")]
        frames: u32,
        /// How many views to take, around the point the scene's camera looks
        /// at. More write `<name>-1.png`, `<name>-2.png` and so on.
        #[arg(long, default_value_t = 1, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=64))]
        views: u32,
        /// Seconds to wait for the capture, counted from the request.
        #[arg(
            long,
            default_value_t = 60,
            value_name = "SECONDS",
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        timeout: u64,
        /// The moment to render, in seconds from the start of the timeline.
        ///
        /// A scene with animated tracks stands still in every other lane, and
        /// this is what makes a picture of second three the picture of second
        /// three: the clock is set, not advanced.
        #[arg(long, value_name = "SECONDS")]
        at: Option<f64>,
        /// Read the still from this `[[cameras]]` entry's image instead of the
        /// main camera's — the offscreen view, at the entry's own size.
        #[arg(long, value_name = "ID")]
        target: Option<String>,
    },
    /// Measure how long this scene takes a frame, and say where the numbers
    /// come from.
    ///
    /// No window and no display server: the scene is rendered into a texture
    /// and every step of the loop is timed. Two distributions are printed —
    /// the whole run, and the part after the shader compiler was done — because
    /// a p99 over a run that spent its first frames compiling is a number
    /// about the compiler. The CSV beside it is one line per frame, so the
    /// summary can be recomputed by something that is not this program.
    Profile {
        /// The scene document to measure.
        scene: PathBuf,
        /// How many frames to measure.
        #[arg(long, default_value_t = 300, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        frames: u64,
        /// Where the per-frame CSV goes.
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
        /// Seconds the whole run may take before it gives up.
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        timeout: u64,
        /// The moment to measure, for a scene whose animations would otherwise
        /// make every frame different.
        #[arg(long, value_name = "SECONDS")]
        at: Option<f64>,
        /// Include GPU queue completion in every measured frame, rather than
        /// only the work the CPU managed to submit.
        #[arg(long)]
        gpu_sync: bool,
        /// Record the main schedule and render-extract phases separately.
        #[arg(long)]
        breakdown: bool,
    },
    /// Open a scene with a panel beside it, and edit it by hand.
    ///
    /// Every change the panel makes is the same call an agent makes —
    /// `object.update` against an expected revision, checked by the plugins and
    /// refused if the scene would get worse — so a person and an agent editing
    /// one scene is one story, not two. `--screenshot` takes a picture of the
    /// editor itself, which is how the panel appears in a report.
    Edit {
        /// The scene document to open.
        scene: PathBuf,
        /// Write a picture of the editor here, then leave.
        #[arg(long, value_name = "PATH")]
        screenshot: Option<PathBuf>,
        /// Not before this many frames.
        #[arg(long, default_value_t = 0, value_name = "N")]
        frames: u32,
        /// Seconds to wait for the screenshot, counted from the request.
        #[arg(
            long,
            default_value_t = 60,
            value_name = "SECONDS",
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        timeout: u64,
        /// The moment to photograph, in seconds from the start of the timeline.
        ///
        /// A picture of an animated scene has to say which instant it is of, or
        /// the same scene gives a different picture on every run — the clock of a
        /// windowed editor follows the wall. `run` has had `--at` since the
        /// stills did; the editor did not, so its screenshots of a moving scene
        /// were not reproducible (measured by a delta review: 155 pixels differed
        /// between two identical runs).
        #[arg(long, value_name = "SECONDS")]
        at: Option<f64>,
        /// An edit to make before the first frame, as `node.axis=value` —
        /// the same call the panel makes. For photographing the editor after a
        /// change without a hand on the mouse.
        #[arg(long, value_name = "NODE.AXIS=VALUE")]
        set: Vec<String>,
    },
    /// Run a scene's physics and write where everything was, step by step.
    ///
    /// No renderer and no display: this is the lane a determinism claim is
    /// checked in. Two runs of the same scene write the same bytes — that is
    /// what "the same seed, the same ten thousand steps" means, and the file is
    /// one line per node per step so anybody can diff it.
    Physics {
        /// The scene document to simulate.
        scene: PathBuf,
        /// How many steps to take.
        #[arg(long, default_value_t = 10_000, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        steps: u64,
        /// Where the trace goes.
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
    },
    /// Write one PNG per frame of a scene's timeline, and the sound beside them.
    ///
    /// No display server: each frame is a headless run with the clock pinned at
    /// that frame's moment, so the folder is a film of the timeline rather than
    /// of whenever the renderer got there. `sound.wav` is `play`'s own mix for
    /// the same duration — the pictures and the samples are of one scene.
    Frames {
        /// The scene document to render.
        scene: PathBuf,
        /// Where the frames and the sound go.
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
        /// How many seconds of the timeline to render.
        #[arg(long, default_value_t = 2.0, value_name = "SECONDS")]
        seconds: f64,
        /// How many frames a second.
        #[arg(long, default_value_t = 12.0, value_name = "N")]
        fps: f64,
        /// Also turn the frames and the sound into one film here, with ffmpeg
        /// on the path. The reading afterwards is `ffprobe`'s, not this
        /// program's.
        #[arg(long, value_name = "PATH")]
        encode: Option<PathBuf>,
    },
    /// Collect the files a scene names into a pack, or check one.
    ///
    /// A pack is what a machine that does not have the author's directory needs:
    /// the bytes, named by their content, and a table saying which document key
    /// wants which file. Which keys are files is the *plugins'* answer, not this
    /// command's — no kind is named here.
    Pack {
        /// The scene document.
        scene: PathBuf,
        /// Where the pack goes (or where it is, with `--check`).
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
        /// Check the pack against the scene instead of writing one.
        #[arg(long)]
        check: bool,
    },
    /// Play a scene's sounds and pace the video against them.
    ///
    /// No window and no sound card: the sounds are mixed into one WAV and the
    /// clock is advanced by the samples that file actually takes, block by
    /// block, exactly as a device callback would. What comes out is the sound
    /// and a per-frame account of how far each video frame was from it — the
    /// measurement M0 asks for ("within one frame, and the pitch never
    /// changes") and the one a ten-minute run can be paced against.
    Play {
        /// The scene document whose sounds to play.
        scene: PathBuf,
        /// How long the timeline lasts, in seconds.
        #[arg(long, default_value_t = 30.0, value_name = "SECONDS")]
        seconds: f64,
        /// The frame rate the video is paced at.
        #[arg(long, default_value_t = 30.0, value_name = "HZ")]
        fps: f64,
        /// The rate the mix and the clock run at.
        #[arg(long, default_value_t = 48_000, value_name = "HZ")]
        sample_rate: u32,
        /// How many channels the mix has.
        #[arg(long, default_value_t = 1, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=8))]
        channels: u16,
        /// Where the sound goes.
        #[arg(long, value_name = "PATH")]
        audio: PathBuf,
        /// Where the per-frame account goes, one line per frame, as CSV.
        #[arg(long, value_name = "PATH")]
        frames: Option<PathBuf>,
    },
    /// Show a scene in a window.
    Run {
        /// The scene document to show.
        scene: PathBuf,
        /// Take one screenshot once the scene has settled, save it here, and exit.
        #[arg(long, value_name = "PATH", conflicts_with_all = &["serve_mcp", "serve_mcp_http"])]
        screenshot: Option<PathBuf>,
        /// Not before this many frames. The capture also waits until the renderer
        /// has nothing left to compile, so a still shows everything in the scene.
        #[arg(long, default_value_t = 0, value_name = "N")]
        frames: u32,
        /// How many views to take, around the point the scene's camera looks
        /// at. One writes the path as given; more write `<name>-1.png`,
        /// `<name>-2.png` and so on, so an eye can compare sides.
        #[arg(long, default_value_t = 1, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=64))]
        views: u32,
        /// Seconds to wait for the screenshot, counted from the request.
        #[arg(
            long,
            default_value_t = 60,
            value_name = "SECONDS",
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        timeout: u64,
        /// The moment to photograph, in seconds from the start of the
        /// timeline: a still of an animated scene has to say which instant it
        /// is of, or the same scene gives a different picture every run.
        #[arg(long, value_name = "SECONDS")]
        at: Option<f64>,
        /// Resize the window to `WIDTHxHEIGHT` once the scene is mounted,
        /// before the screenshot. This exercises the runtime resize — the
        /// backend resizes the window, `WindowResized` goes out and the
        /// camera refits — which a document that merely declares its size
        /// never does. The capture is written at the resized size.
        #[arg(
            long,
            value_name = "WIDTHxHEIGHT",
            requires = "screenshot",
            conflicts_with = "watch"
        )]
        resize: Option<String>,
        /// Re-read the scene file whenever it changes, and show the new
        /// document within a frame or two.
        ///
        /// What is watched is the file's own bytes, every fifty milliseconds:
        /// a document that is being written is often wrong for a moment, and
        /// a version the plugins refuse keeps the scene as it was rather than
        /// blanking the window.
        #[arg(long, conflicts_with = "screenshot")]
        watch: bool,
        /// Serve the scene's tools over the Model Context Protocol, on this
        /// process's standard input and output, and show every change in the
        /// window as it is made.
        ///
        /// A client launches `midori` with this flag and talks to it on its
        /// standard streams. Closing the input is how the client says it is
        /// done, and the window then closes.
        #[arg(long)]
        serve_mcp: bool,
        /// Also serve the scene's tools over a minimal HTTP/1.1 face on this
        /// address — one `POST /mcp`, one JSON-RPC object in, one JSON object
        /// out — for connectors that open one connection per call.
        ///
        /// The face listens on loopback addresses only: this first slice is
        /// for the connectors on this machine, and a non-loopback address is
        /// refused before the window opens. It may be given together with
        /// `--serve-mcp` or instead of it; the two faces share the one scene,
        /// and each keeps a protocol server of its own.
        #[arg(long, value_name = "ADDR")]
        serve_mcp_http: Option<String>,
        /// While serving or watching, write pictures of the window into this directory,
        /// as `frame-<n>.png` (named for the frame each is of), with
        /// `edits.jsonl` and a `ready` marker beside them.
        ///
        /// One picture at a time, each after the one before has been written:
        /// a picture per capture, not per frame — the renderer takes one per
        /// frame and declines a second request for the same window. A capture
        /// the renderer never delivers ends the run with a failure rather than
        /// leaving a directory with a frame missing.
        #[arg(long, value_name = "DIR")]
        capture_dir: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let code = match execute(Cli::parse()) {
        Ok(status) => status.code(),
        Err(error) => {
            eprintln!("midori: {error}");
            error.status().code()
        }
    };
    // Status codes are 0..=255 by construction; the cast cannot lose anything.
    ExitCode::from(code as u8)
}

/// The directory a scene's files are read from: the scene's own.
///
/// A scene names a model, a font or a sound by a path relative to itself, so
/// that a scene and its files travel together.
fn asset_root(scene: &Path) -> Option<PathBuf> {
    let parent = scene.parent()?;
    Some(if parent.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        parent.to_path_buf()
    })
}

/// A directory frames can be recorded into, made if it has to be.
///
/// Absolute, so that the frames go where the caller meant them however the
/// process's working directory moves; refused when something that is not a
/// directory is already there, before a window is opened for them.
fn recording_dir(dir: &Path) -> Result<PathBuf, CliError> {
    if dir.exists() && !dir.is_dir() {
        return Err(CliError::Usage(format!(
            "{} is not a directory: frames are recorded into a directory",
            dir.display()
        )));
    }
    std::fs::create_dir_all(dir).map_err(CliError::Output)?;
    std::fs::canonicalize(dir).map_err(CliError::Output)
}

fn execute(cli: Cli) -> Result<Status, CliError> {
    match cli.command {
        Command::Timebase {
            seconds,
            fps,
            sample_rate,
            jitter,
            verbose,
        } => {
            if !(seconds.is_finite() && seconds > 0.0) {
                return Err(CliError::Usage(
                    "--seconds must be a positive number of seconds".into(),
                ));
            }
            if !(fps.is_finite() && fps > 0.0) {
                return Err(CliError::Usage(
                    "--fps must be a positive frame rate".into(),
                ));
            }
            if sample_rate == 0 {
                return Err(CliError::Usage("--sample-rate must be positive".into()));
            }
            if !jitter.is_finite() {
                return Err(CliError::Usage("--jitter must be a number".into()));
            }
            let report = midori_cli::timebase_report(seconds, fps, sample_rate, jitter);
            let mut out = std::io::stdout().lock();
            midori_cli::print_timebase(&report, verbose, &mut out)?;
            Ok(Status::Success)
        }
        Command::Render {
            scene,
            out,
            frames,
            views,
            timeout,
            at,
            target,
        } => {
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = official_plugins()?;
            check_still_path(&out)?;
            ensure_parent_dir(&out)?;
            let refused = {
                let mut issues = std::io::stderr().lock();
                refuse_if_issues_in(&scene, &registry, assets.clone(), &mut issues)?
            };
            if let Some(status) = refused {
                return Ok(status);
            }
            // `--target <id>` reads an offscreen camera's image: the file is
            // that entry's own size, and the id has to name one.
            let offscreen = target.as_ref().and_then(|id| {
                scene
                    .cameras
                    .iter()
                    .find(|camera| camera.id == *id)
                    .map(|camera| (camera.width, camera.height))
            });
            if let Some(id) = &target
                && offscreen.is_none()
            {
                let mut issues = std::io::stderr().lock();
                let _ = writeln!(
                    issues,
                    "midori: `--target {id}` names no `[[cameras]]` entry in this scene"
                );
                return Ok(Status::Failure(EXIT_TOOL));
            }
            let window = scene.window.clone().unwrap_or_default();
            let size = offscreen.unwrap_or((window.width, window.height));
            let request = ScreenshotRequest {
                path: out,
                views,
                after_frames: frames,
                timeout: Duration::from_secs(timeout),
                resize: None,
                target: target.clone(),
            };
            let app = headless_app(scene, registry, Some(request), size, assets, at);
            Ok(run_headless(app, Duration::from_secs(timeout + 60)))
        }
        Command::Profile {
            scene,
            frames,
            out,
            timeout,
            at,
            gpu_sync,
            breakdown,
        } => {
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = official_plugins()?;
            let refused = {
                let mut issues = std::io::stderr().lock();
                refuse_if_issues_in(&scene, &registry, assets.clone(), &mut issues)?
            };
            if let Some(status) = refused {
                return Ok(status);
            }
            let window = scene.window.clone().unwrap_or_default();
            let size = (window.width, window.height);
            // A profile is a still lane with a different ending: the same
            // application, driven by this program, measured step by step.
            // No still lane at all: this run measures, it does not photograph.
            let app = headless_app(scene, registry, None, size, assets, at);
            let (profile, status) = midori_cli::profile_app_with_options(
                app,
                frames,
                Duration::from_secs(timeout),
                gpu_sync,
                breakdown,
            );
            midori_cli::write_profile_csv(&profile, &out)?;
            let mut stdout = std::io::stdout().lock();
            midori_cli::print_profile(&profile, &mut stdout)?;
            Ok(status)
        }
        Command::Edit {
            scene,
            screenshot,
            frames,
            timeout,
            at,
            set,
        } => {
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = official_plugins()?;
            let request = match screenshot {
                Some(path) => {
                    check_still_path(&path)?;
                    ensure_parent_dir(&path)?;
                    Some(ScreenshotRequest {
                        path,
                        views: 1,
                        after_frames: frames.max(6),
                        timeout: Duration::from_secs(timeout),
                        resize: None,
                        target: None,
                    })
                }
                None => None,
            };
            let mut scripted = Vec::new();
            for text in &set {
                scripted.push(midori_cli::editor::Scripted::parse(text).map_err(CliError::Usage)?);
            }
            let mut app = midori_cli::editor::editor_app_with(
                scene, registry, request, assets, &scripted, at,
            );
            Ok(app.run().into())
        }
        Command::Physics { scene, steps, out } => {
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = official_plugins()?;
            let refused = {
                let mut issues = std::io::stderr().lock();
                refuse_if_issues_in(&scene, &registry, assets, &mut issues)?
            };
            if let Some(status) = refused {
                return Ok(status);
            }
            let ended = midori_cli::physics_trace(&scene, steps, &out)?;
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{steps} step(s):")?;
            for (node, at) in &ended {
                writeln!(
                    stdout,
                    "  {node}: [{:.3}, {:.3}, {:.3}]",
                    at[0], at[1], at[2]
                )?;
            }
            Ok(Status::Success)
        }
        Command::Frames {
            scene,
            out,
            seconds,
            fps,
            encode,
        } => {
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = Arc::new(official_plugins()?);
            let refused = {
                let mut issues = std::io::stderr().lock();
                refuse_if_issues_in(&scene, &registry, assets.clone(), &mut issues)?
            };
            if let Some(status) = refused {
                return Ok(status);
            }
            let window = scene.window.clone().unwrap_or_default();
            let (written, audio) = midori_cli::frames_in(
                &scene,
                registry,
                assets,
                &out,
                seconds,
                fps,
                (window.width, window.height),
            )?;
            let mut stdout = std::io::stdout().lock();
            writeln!(
                stdout,
                "{written} frame(s) at {fps} fps into {} and {}",
                out.display(),
                audio.display()
            )?;
            if let Some(film) = encode {
                ensure_parent_dir(&film)?;
                let reading = midori_cli::encode_film(&out, fps, &film)?;
                writeln!(stdout, "the film: {}", film.display())?;
                writeln!(stdout, "what ffprobe says: {reading}")?;
            }
            Ok(Status::Success)
        }
        Command::Pack { scene, out, check } => {
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = official_plugins()?;
            // The same refusal every other arm makes: a pack of a document the
            // plugins reject is a pack that cannot run, and `--check` would
            // bless it. (Measured by an independent review: a `scene = 5` on a
            // one-scene file packed and checked clean while `validate` said 1
            // issue.)
            let refused = {
                let mut issues = std::io::stderr().lock();
                refuse_if_issues_in(&scene, &registry, assets.clone(), &mut issues)?
            };
            if let Some(status) = refused {
                return Ok(status);
            }
            let mut stdout = std::io::stdout().lock();
            if check {
                let manifest = std::fs::read_to_string(out.join("pack.toml")).map_err(|error| {
                    CliError::Usage(format!(
                        "cannot read {}: {error}",
                        out.join("pack.toml").display()
                    ))
                })?;
                let packed = midori_cli::Packed::from_toml(&manifest).map_err(CliError::Usage)?;
                let wrong = midori_cli::pack_check(&packed, &out, Some((&scene, &registry)));
                for line in &wrong {
                    writeln!(stdout, "✗ {line}")?;
                }
                if wrong.is_empty() {
                    writeln!(
                        stdout,
                        "{} file(s) in the pack, all matching the scene",
                        packed.files.len()
                    )?;
                    return Ok(Status::Success);
                }
                return Ok(Status::Failure(EXIT_ISSUES));
            }
            // The scene's own directory when it has one, the current directory
            // otherwise: a pack is made from wherever the scene's files are.
            let root = assets.clone().unwrap_or_else(|| PathBuf::from("."));
            // Said out loud rather than silently fixed: an absolute path is one
            // the engine will not load (the asset root is the scene's own
            // directory), and a pack carries the bytes beside the scene — so the
            // pack works where the scene did not. A delta review called that a
            // silent repair, and it is.
            for (node, key, named) in midori_cli::files_of(&scene, &registry) {
                if std::path::Path::new(&named).is_absolute() {
                    eprintln!(
                        "midori: node `{node}` names `{named}` with `{key}`, an absolute path, which the engine will not load; the pack carries the bytes beside the scene instead"
                    );
                }
            }
            let packed = midori_cli::pack_in(&scene, &registry, &root, &out)?;
            writeln!(
                stdout,
                "{} file(s) packed for scene `{}` into {}",
                packed.files.len(),
                packed.scene,
                out.display()
            )?;
            for file in &packed.files {
                writeln!(
                    stdout,
                    "  {} (node `{}`) -> {} , {} bytes",
                    file.named, file.node, file.packed, file.bytes
                )?;
            }
            Ok(Status::Success)
        }
        Command::Play {
            scene,
            seconds,
            fps,
            sample_rate,
            channels,
            audio,
            frames,
        } => {
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = official_plugins()?;
            let playback = midori_cli::play_in(
                &scene,
                &registry,
                assets,
                midori_cli::PlaybackSpec {
                    seconds,
                    frames_per_second: fps,
                    sample_rate,
                    channels,
                },
                &audio,
            )?;
            if let Some(path) = frames {
                midori_cli::write_frame_csv(&playback, &path)?;
            }
            let mut out = std::io::stdout().lock();
            midori_cli::print_playback(&playback, &mut out)?;
            Ok(if playback.passed() {
                Status::Success
            } else {
                Status::Failure(EXIT_ISSUES)
            })
        }
        Command::Plugins => {
            let registry = official_plugins()?;
            let mut out = std::io::stdout().lock();
            list_plugins(&registry, &mut out)?;
            Ok(Status::Success)
        }
        Command::Validate { scene } => {
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = official_plugins()?;
            let mut out = std::io::stdout().lock();
            let issues = validate_in(&scene, &registry, assets, &mut out)?;
            Ok(if issues == 0 {
                Status::Success
            } else {
                Status::Failure(EXIT_ISSUES)
            })
        }
        Command::Run {
            scene,
            screenshot,
            frames,
            views,
            timeout,
            at,
            resize,
            watch,
            serve_mcp,
            serve_mcp_http,
            capture_dir,
        } => {
            let resize = match resize {
                Some(text) => Some(midori_cli::parse_size(&text).map_err(CliError::Usage)?),
                None => None,
            };
            let scene_path = scene.clone();
            let assets = asset_root(&scene);
            let scene = load_scene(&scene)?;
            let registry = official_plugins()?;
            // The standard-error lock is taken for the check alone and is
            // gone before the application runs: Bevy logs to standard error
            // from its own threads, and a lock held across the run would
            // deadlock the first system that logs.
            let refused = {
                let mut issues = std::io::stderr().lock();
                refuse_if_issues_in(&scene, &registry, assets.clone(), &mut issues)?
            };
            if let Some(status) = refused {
                return Ok(status);
            }
            if serve_mcp || watch || serve_mcp_http.is_some() {
                if capture_dir.is_some() && !(serve_mcp || watch || serve_mcp_http.is_some()) {
                    unreachable!("clap requires one of them");
                }
                let capture_dir = match capture_dir {
                    Some(dir) => Some(recording_dir(&dir)?),
                    None => None,
                };
                let registry = Arc::new(registry);
                // Every write the tools admit is judged by the same plugins,
                // on the same files, as the check that just passed.
                let live = Arc::new(live_scene(
                    scene.clone(),
                    Arc::clone(&registry),
                    assets.clone(),
                ));
                let stop = Arc::new(AtomicBool::new(false));
                let serving = Serving {
                    live: Arc::clone(&live),
                    stop: Arc::clone(&stop),
                };
                // A shot photographs the document as it stands, with the
                // renderer this binary runs, in the scene's own directory.
                if (serve_mcp || serve_mcp_http.is_some())
                    && let Some(root) = &assets
                {
                    live.set_shot_shooter(midori_cli::mcp_shot_shooter(root.clone()));
                }
                // The face binds before the application is built — and before
                // the window's plugins are, which are the first thing that
                // needs a screen. A refusal — an address that is not loopback,
                // a port taken — is an exit status and a line, and no window is
                // ever asked for.
                if let Some(addr) = &serve_mcp_http {
                    let face = spawn_http(&live, &stop, addr).map_err(|error| {
                        CliError::Usage(format!("cannot serve the tools on {addr}: {error}"))
                    })?;
                    eprintln!("midori: serving the tools on http://{}/mcp", face.addr);
                    // The accept loop runs detached from here: the stop flag
                    // ends it, and the process's own exit — the window closing
                    // — takes it down with everything else.
                }
                let mut app = build_app_serving_in(
                    scene.clone(),
                    Arc::clone(&registry),
                    None,
                    assets.clone(),
                    Some((serving, capture_dir)),
                );
                if serve_mcp {
                    spawn_stdio(&live, &stop)?;
                }
                if watch {
                    // The scene's own file, read again whenever it changes.
                    spawn_watch(
                        scene_path,
                        Arc::clone(&live),
                        Arc::clone(&stop),
                        assets.clone(),
                        registry,
                    )?;
                }
                return Ok(app.run().into());
            }
            let request = match screenshot {
                Some(path) => {
                    check_still_path(&path)?;
                    ensure_parent_dir(&path)?;
                    Some(ScreenshotRequest {
                        path,
                        views,
                        after_frames: frames,
                        timeout: Duration::from_secs(timeout),
                        resize,
                        target: None,
                    })
                }
                None => None,
            };
            let frame_rate = scene
                .window
                .as_ref()
                .map_or(60.0, |window| window.frames_per_second());
            let mut app = build_app_in(scene, registry, request, assets);
            if let Some(at) = at {
                app.insert_resource(midori_cli::PinnedClock(true));
                app.insert_resource(midori_plugin_anim::SceneClock::at(at));
                app.insert_resource(midori_plugin_anim::SceneFrame::at_seconds(at, frame_rate));
            }
            Ok(app.run().into())
        }
    }
}
