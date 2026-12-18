//! End-to-end tests of the `midori` binary: each runs the real executable and
//! asserts on its exit status and output. None of them opens a window.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn midori(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_midori"))
        .args(args)
        .output()
        .expect("the `midori` binary was built for this test")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

/// The exit code; a process killed by a signal reads as -1 so that it can
/// never pass an assertion that expects a real code.
fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or(-1)
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn scene(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("scenes")
        .join(name);
    path.canonicalize().unwrap()
}

/// Writes `text` to a scratch scene file and returns its path.
fn scratch(name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("midori-cli-{}-{}", name, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("scene.toml");
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_shipped_scene_validates_cleanly() {
    for (name, nodes) in [("hello.toml", 10), ("shapes.toml", 4)] {
        let output = midori(&["validate", &scene(name).display().to_string()]);
        assert_eq!(code(&output), 0, "{}", stderr(&output));
        let text = stdout(&output);
        let head = text.lines().next().unwrap();
        assert!(
            head.ends_with(&format!("{nodes} node(s)")),
            "{name}: {head}"
        );
        assert!(text.ends_with("0 issue(s)\n"), "{name}: {text}");
    }
}

#[test]
fn validate_prints_the_tree_with_the_plugin_that_interprets_each_node() {
    let output = midori(&["validate", &scene("shapes.toml").display().to_string()]);
    let text = stdout(&output);
    assert_eq!(
        text,
        "scene `shapes` (schema 1): 4 node(s)\n\
         plate        shape.rect     → midori-shape\n\
         marker       shape.rect     → midori-shape\n\
         stripe       shape.rect     → midori-shape\n\
         label        ui.text        → midori-ui\n\
         0 issue(s)\n"
    );
}

#[test]
fn an_unknown_kind_is_refused_and_names_what_is_available() {
    let path = scratch(
        "unknown-kind",
        "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"graph.node\"\n",
    );
    let output = midori(&["validate", &path.display().to_string()]);
    assert_eq!(code(&output), 1);
    let text = stdout(&output);
    assert!(
        text.contains("n            graph.node     → <no plugin>"),
        "{text}"
    );
    assert!(
        text.contains("✗ node `n`: no plugin provides kind `graph.node`"),
        "{text}"
    );
    assert!(text.ends_with("1 issue(s)\n"), "{text}");
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn plugin_problems_are_refused_before_a_window_opens() {
    let path = scratch(
        "bad-config",
        "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"ui.text\"\n[nodes.config]\ntxt = \"x\"\n",
    );
    let output = midori(&["run", &path.display().to_string()]);
    assert_eq!(code(&output), 1);
    let text = stderr(&output);
    assert!(
        text.contains("✗ node `n`: invalid config: unknown field `txt`"),
        "{text}"
    );
    assert!(text.ends_with("1 issue(s)\n"), "{text}");
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_document_that_breaks_the_envelope_is_refused() {
    let path = scratch(
        "schema",
        "schema = 2\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"ui.node\"\n",
    );
    let output = midori(&["validate", &path.display().to_string()]);
    assert_eq!(code(&output), 1);
    assert!(
        stdout(&output).contains("✗ unsupported schema 2 (this engine speaks schema 1)"),
        "{}",
        stdout(&output)
    );
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_document_no_plugin_can_mount_is_still_only_an_issue() {
    // The envelope is fine and so are both kinds, but the node's transform
    // cannot apply to an interface node.
    let path = scratch(
        "transform",
        "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"ui.node\"\n[nodes.transform]\nx = 1.0\n",
    );
    let output = midori(&["validate", &path.display().to_string()]);
    assert_eq!(code(&output), 1);
    assert!(
        stdout(&output).contains("`transform` has no effect on interface nodes"),
        "{}",
        stdout(&output)
    );
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_missing_scene_is_a_usage_error() {
    let output = midori(&["validate", "/nonexistent/midori-scene.toml"]);
    assert_eq!(code(&output), 2);
    assert!(
        stderr(&output).contains("midori: cannot read scene"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn text_that_is_not_a_scene_document_is_a_wrong_scene() {
    // Exit status 1, not 2: the tool worked, the scene is what is wrong.
    let path = scratch("not-toml", "this is not = = toml\n");
    let output = midori(&["validate", &path.display().to_string()]);
    assert_eq!(code(&output), 1);
    assert!(
        stderr(&output).contains("is not a valid scene document"),
        "{}",
        stderr(&output)
    );
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_zero_screenshot_timeout_is_a_usage_error() {
    // Rejected by the argument parser, before any scene is read.
    let output = midori(&[
        "run",
        &scene("shapes.toml").display().to_string(),
        "--screenshot",
        "/tmp/midori-never-written.png",
        "--timeout",
        "0",
    ]);
    assert_eq!(code(&output), 2);
    assert!(stderr(&output).contains("timeout"), "{}", stderr(&output));
}

#[test]
fn a_screenshot_path_that_cannot_name_a_still_costs_nothing() {
    // Refused before a window opens and before a directory is made for it.
    let fresh = std::env::temp_dir().join(format!("midori-never-made-{}", std::process::id()));
    assert!(!fresh.exists());
    let without_extension = fresh.join("shots").join("still");
    let output = midori(&[
        "run",
        &scene("shapes.toml").display().to_string(),
        "--screenshot",
        &without_extension.display().to_string(),
    ]);
    assert_eq!(code(&output), 2);
    assert!(
        stderr(&output).contains("has no file extension"),
        "{}",
        stderr(&output)
    );
    assert!(
        !fresh.exists(),
        "nothing was created for a path that cannot be written"
    );

    std::fs::create_dir_all(&fresh).unwrap();
    let output = midori(&[
        "run",
        &scene("shapes.toml").display().to_string(),
        "--screenshot",
        &fresh.display().to_string(),
    ]);
    assert_eq!(code(&output), 2);
    assert!(
        stderr(&output).contains("is a directory"),
        "{}",
        stderr(&output)
    );
    std::fs::remove_dir_all(&fresh).unwrap();
}

#[test]
fn a_still_format_this_build_does_not_write_is_refused_before_the_scene_runs() {
    // Before a window opens, before a directory is made — and before the
    // scene is rendered for nothing.
    let fresh = std::env::temp_dir().join(format!("midori-not-png-{}", std::process::id()));
    let output = midori(&[
        "run",
        &scene("shapes.toml").display().to_string(),
        "--screenshot",
        &fresh.join("shots").join("still.jpg").display().to_string(),
    ]);
    assert_eq!(code(&output), 2);
    assert!(
        stderr(&output).contains("a format this build does not write"),
        "{}",
        stderr(&output)
    );
    assert!(
        !fresh.exists(),
        "nothing was created for a still that cannot be written"
    );
}

#[test]
fn the_timebase_report_measures_video_against_the_audio_clock() {
    let output = midori(&[
        "timebase",
        "--seconds",
        "2",
        "--fps",
        "30",
        "--jitter",
        "0.1",
    ]);
    assert_eq!(code(&output), 0);
    let text = stdout(&output);
    assert!(
        text.contains("60 frames at 30 fps against a 48000 Hz audio clock"),
        "{text}"
    );
    assert!(text.contains("sound is never stretched"), "{text}");
    assert!(text.contains("yes within one frame of the sound"), "{text}");
    // A burst of lateness means frames were actually dropped, not a report
    // that only ever shows zero.
    assert!(text.contains("held or dropped"), "{text}");
    let dropped: usize = text
        .lines()
        .find(|line| line.contains("held or dropped"))
        .and_then(|line| line.split_whitespace().nth(5))
        .and_then(|count| count.parse().ok())
        .unwrap_or(0);
    assert!(dropped > 0, "the burst must cost frames: {text}");
}

#[test]
fn a_timebase_run_that_cannot_measure_anything_is_a_usage_error() {
    // Numbers that cannot make a run are refused with the tool's own status,
    // rather than printing a report of zero frames that says "within one
    // frame".
    for arguments in [
        vec!["timebase", "--seconds", "0"],
        vec!["timebase", "--seconds", "-5"],
        vec!["timebase", "--fps", "0"],
        vec!["timebase", "--fps", "-30"],
        vec!["timebase", "--fps", "NaN"],
        vec!["timebase", "--sample-rate", "0"],
        vec!["timebase", "--jitter", "NaN"],
    ] {
        let output = midori(&arguments);
        assert_eq!(code(&output), 2, "{arguments:?}: {}", stderr(&output));
        assert!(
            !stdout(&output).contains("within one frame"),
            "{arguments:?}"
        );
    }
}

#[test]
fn plugins_lists_the_official_kinds() {
    let output = midori(&["plugins"]);
    assert_eq!(code(&output), 0);
    let text = stdout(&output);
    assert!(text.starts_with("8 plugin(s)\n"), "{text}");
    let rows: Vec<&str> = text.lines().skip(1).collect();
    assert_eq!(rows.len(), 22, "one line per kind: {text}");
    for (row, (kind, plugin)) in rows.iter().zip([
        ("anim.fsm", "midori-anim"),
        ("anim.morph", "midori-anim"),
        ("anim.rotation", "midori-anim"),
        ("anim.track", "midori-anim"),
        ("anim.vector", "midori-anim"),
        ("light.ambient", "midori-light"),
        ("light.directional", "midori-light"),
        ("light.environment", "midori-light"),
        ("light.headlight", "midori-light"),
        ("light.hemisphere", "midori-light"),
        ("light.point", "midori-light"),
        ("light.rect", "midori-light"),
        ("light.spot", "midori-light"),
        ("model.gltf", "midori-model"),
        ("particles.field", "midori-particles"),
        ("physics.body", "midori-physics"),
        ("physics.world", "midori-physics"),
        ("shape.rect", "midori-shape"),
        ("sound.bus", "midori-sound"),
        ("sound.wav", "midori-sound"),
        ("ui.node", "midori-ui"),
        ("ui.text", "midori-ui"),
    ]) {
        let mut parts = row.split_whitespace();
        assert_eq!(parts.next(), Some(kind), "{row:?}");
        assert_eq!(parts.next(), Some(plugin), "{row:?}");
        assert!(parts.count() >= 4, "a summary follows, in {row:?}");
    }
    // The columns line up, whatever width they are padded to: where the plugin
    // name starts is the same on every row. A listing is read as a table.
    let column = |row: &str| row.find("midori-").expect("a plugin name");
    assert!(
        rows.iter().all(|row| column(row) == column(rows[0])),
        "the plugin column is not straight: {text}"
    );
}

#[test]
fn help_names_every_command() {
    for args in [&["--help"][..], &["run", "--help"][..]] {
        let output = midori(args);
        assert_eq!(code(&output), 0);
    }
    let text = stdout(&midori(&["--help"]));
    for command in ["validate", "plugins", "run"] {
        assert!(text.contains(command), "{command} missing from {text}");
    }
    let text = stdout(&midori(&["run", "--help"]));
    for flag in ["--screenshot", "--frames", "--timeout"] {
        assert!(text.contains(flag), "{flag} missing from {text}");
    }
}
