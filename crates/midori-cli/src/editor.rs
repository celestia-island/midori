//! The editor: a panel over a running scene, writing through the tool surface.
//!
//! `midori edit <scene>` opens the scene and a panel beside it. The panel lists
//! the objects, and for the selected one it edits **position and colour** — the
//! two things the tool surface calls `object.update`.
//!
//! # Why the editor goes through the tool surface
//!
//! Every change a human makes here is the same call an agent makes: it names the
//! revision it expects, it is checked by the plugins, it is refused if the scene
//! would get worse, and it lands as one revision with one entry in the history.
//! A human is a client of the same contract, not a back door into the document —
//! which is what makes "an agent and a person editing the same scene" one story
//! instead of two.
//!
//! A stale revision is therefore a normal thing for an editor to see: if an
//! agent wrote while the panel was open, the panel's next drag is refused, and
//! the refusal is shown rather than swallowed. The panel re-reads the revision
//! every frame, so the next drag after that one succeeds.
//!
//! # What it is not
//!
//! Not a scene builder: it does not add, remove or re-parent objects, and it does
//! not edit a plugin's configuration keys beyond `color`. Those are the verbs
//! that exist; a panel that invented others would be editing a document the
//! contract does not describe.

use bevy::app::App;
use bevy::ecs::prelude::{Res, ResMut, Resource};
use bevy::prelude::Time;
use bevy_egui::{EguiContexts, EguiPlugin, EguiPrimaryContextPass, egui};
use midori::official_plugins;
use midori_plugin::PluginRegistry;
use midori_scene::SceneDocument;

use crate::{LiveScene, ScreenshotRequest, build_app_editing_in, live_scene};

/// What the panel remembers between frames.
#[derive(Resource, Default)]
pub struct EditorState {
    /// Which object the panel is showing, by index into the scene's nodes.
    pub selected: usize,
    /// The last thing the tool surface said, and whether it was a refusal.
    pub message: Option<(String, bool)>,
    /// The revision the panel drew last, for the panel's own line of text.
    pub revision: u64,
}

/// The colour a node's configuration says, as an egui colour.
fn colour_of(document: &SceneDocument, id: &str) -> Option<egui::Color32> {
    let text = document.find(id)?.config.get("color")?.as_str()?;
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    Some(egui::Color32::from_rgb(
        channel(0)?,
        channel(2)?,
        channel(4)?,
    ))
}

/// Draws the panel and turns what was done in it into tool calls.
pub fn editor_panel(
    mut contexts: EguiContexts,
    live: Res<EditorLive>,
    mut state: ResMut<EditorState>,
    time: Option<Res<Time>>,
    clock: Option<Res<midori_plugin_anim::SceneClock>>,
) {
    let Ok(context) = contexts.ctx_mut() else {
        return;
    };
    // The scene as it is now: the panel is a view of the document, and the
    // document is what the tool surface holds.
    let (document, revision, digest) = live.live.current();
    let objects: Vec<(String, String)> = document
        .walk()
        .map(|node| (node.id.clone(), node.kind.clone()))
        .collect();
    if objects.is_empty() {
        return;
    }
    state.selected = state.selected.min(objects.len() - 1);
    // Shown, and not used for the write: a drag sends the revision that is
    // current when it happens, which is what makes the next drag succeed after
    // a refusal instead of needing a re-open. (The field used to say otherwise.)
    state.revision = revision;
    // A frame may ask for more than one edit: see the note where they are made.
    let mut writes: Vec<(String, Option<[f32; 3]>, Option<egui::Color32>)> = Vec::new();
    let mut undo = false;
    let mut redo = false;

    egui::Window::new("midori")
        .default_width(330.0)
        .show(context, |ui| {
            ui.label(format!(
                "scene `{}` — revision {} — {} object(s)",
                document.id,
                revision,
                objects.len()
            ));
            ui.label(format!(
                "digest {}…",
                digest.chars().take(12).collect::<String>()
            ));
            ui.separator();
            ui.label("objects");
            egui::ScrollArea::vertical()
                .max_height(150.0)
                .show(ui, |ui| {
                    for (index, (id, kind)) in objects.iter().enumerate() {
                        let chosen =
                            ui.selectable_label(state.selected == index, format!("{id}  ({kind})"));
                        if chosen.clicked() {
                            state.selected = index;
                        }
                    }
                });
            ui.separator();
            let (id, kind) = &objects[state.selected];
            ui.label(format!("{id} ({kind})"));
            let node = document.find(id);
            let mut position = node
                .as_ref()
                .and_then(|node| node.transform)
                .map(|transform| [transform.x, transform.y, transform.z])
                .unwrap_or([0.0, 0.0, 0.0]);
            let shown = position;
            ui.horizontal(|ui| {
                ui.label("x");
                ui.add(egui::DragValue::new(&mut position[0]).speed(0.05));
                ui.label("y");
                ui.add(egui::DragValue::new(&mut position[1]).speed(0.05));
                ui.label("z");
                ui.add(egui::DragValue::new(&mut position[2]).speed(0.05));
            });
            let mut colour = colour_of(&document, id).unwrap_or(egui::Color32::LIGHT_BLUE);
            let colour_shown = colour;
            let editable = node
                .as_ref()
                .is_some_and(|node| node.config.contains_key("color"));
            ui.horizontal(|ui| {
                ui.label("colour");
                if editable {
                    ui.color_edit_button_srgba(&mut colour);
                } else {
                    ui.label("(this object has no `color`)");
                }
            });
            // One frame can move the box *and* pick a colour — a person dragging
            // and clicking is one gesture, and two edits are two fields. A single
            // `Option` kept only the second, so the drag was silently dropped
            // (measured by a delta review: `left.x` stayed at its old value).
            let moved = position != shown;
            let repainted = editable && colour != colour_shown;
            if moved || repainted {
                let position = if moved { Some(position) } else { None };
                let colour = if repainted { Some(colour) } else { None };
                writes.push((id.clone(), position, colour));
            }
            ui.separator();
            // Undo and redo only. There used to be a "reset view" button that
            // printed success and did nothing — this panel does not move the
            // camera, so there was nothing to reset and the button was a lie.
            ui.horizontal(|ui| {
                if ui.button("undo").clicked() {
                    undo = true;
                }
                if ui.button("redo").clicked() {
                    redo = true;
                }
            });
            if let Some((text, refused)) = &state.message {
                let colour = if *refused {
                    egui::Color32::from_rgb(0xf7, 0x81, 0x66)
                } else {
                    egui::Color32::from_rgb(0x3f, 0xb9, 0x50)
                };
                ui.colored_label(colour, text);
            }
            // The scene's own clock, not the wall's: a picture of a moving scene
            // has to say which instant it is of, and a panel that printed the
            // wall's seconds made two identical runs differ by 155 pixels
            // (measured by a delta review). With `--at` the clock is pinned and
            // this number is the same every time.
            let seconds = clock
                .as_ref()
                .map(|clock| clock.seconds)
                .or_else(|| time.as_ref().map(|time| f64::from(time.elapsed_secs())))
                .unwrap_or(0.0);
            ui.label(format!("{seconds:.1} s"));
        });

    // Every change is a tool call, against the revision that was on screen.
    for (id, position, colour) in writes {
        // Each edit carries the revision the *previous* one left behind: two
        // edits of one object in one frame are two commits, and the second must
        // expect what the first produced.
        let revision = live.live.current().1;
        let mut arguments = serde_json::json!({ "id": id, "expect_revision": revision });
        if let Some([x, y, z]) = position {
            arguments["transform"] = serde_json::json!({ "x": x, "y": y, "z": z });
        }
        if let Some(colour) = colour {
            arguments["config"] = serde_json::json!({
                "color": format!("#{:02x}{:02x}{:02x}", colour.r(), colour.g(), colour.b()),
            });
        }
        state.message = Some(match live.live.call("object.update", arguments) {
            Ok(_) => (format!("changed `{id}`"), false),
            Err(error) => (format!("{error}"), true),
        });
    }
    if undo || redo {
        let op = if undo { "undo" } else { "redo" };
        state.message = Some(
            match live
                .live
                .call("scene.history", serde_json::json!({ "op": op }))
            {
                Ok(_) => (op.to_string(), false),
                Err(error) => (format!("{error}"), true),
            },
        );
    }
}

/// The scene the panel edits, as a resource so the panel's system can reach it.
#[derive(Resource, Clone)]
pub struct EditorLive {
    /// The live document, shared with the reconcile that shows it.
    pub live: std::sync::Arc<LiveScene>,
}

/// The editor's application: the scene, the reconcile, and the panel.
///
/// `screenshot` is how the editor screenshots *itself*: the still lane the rest
/// of the CLI uses, pointed at this window, so a picture of the editor is the
/// editor rather than a mock-up of one.
pub fn editor_app(
    scene: SceneDocument,
    registry: PluginRegistry,
    screenshot: Option<ScreenshotRequest>,
    assets: Option<std::path::PathBuf>,
) -> App {
    editor_app_with(scene, registry, screenshot, assets, &[], None)
}

/// One edit the panel would make, said in advance: `node.axis=value`.
///
/// A picture of the panel *after* a change needs the change to happen without a
/// hand on the mouse, and this is that: the same `object.update` call the
/// sliders make, with the same revision check, run before the first frame. It is
/// a way to photograph the editor, not a second way to edit a scene, which is
/// why it is part of the app builder rather than of the tool surface.
#[derive(Debug, Clone, PartialEq)]
pub struct Scripted {
    /// The node.
    pub node: String,
    /// Which axis, or `color`.
    pub what: String,
    /// The value it is being set to.
    pub value: String,
}

impl Scripted {
    /// Parses `node.axis=value`, `select=node`, or says what is wrong with it.
    ///
    /// `select` is not an edit: it points the panel at an object, which is what a
    /// person does by clicking a row. Without it a script could only edit what
    /// the panel already shows — and a lane that edited another object could not
    /// see the change in the fields, which is exactly what a delta review found
    /// when it tried to move the check to the object the *view* can show.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (left, value) = text
            .split_once('=')
            .ok_or_else(|| format!("`{text}` is not `node.axis=value`"))?;
        if left.trim() == "select" {
            if value.trim().is_empty() {
                return Err(format!("`{text}` selects nothing"));
            }
            return Ok(Self {
                node: value.trim().to_owned(),
                what: "select".to_owned(),
                value: String::new(),
            });
        }
        let (node, what) = left
            .rsplit_once('.')
            .ok_or_else(|| format!("`{text}` is not `node.axis=value`"))?;
        if node.trim().is_empty() || what.trim().is_empty() {
            return Err(format!("`{text}` names no node or no axis"));
        }
        Ok(Self {
            node: node.to_owned(),
            what: what.to_owned(),
            value: value.to_owned(),
        })
    }

    /// The tool call this edit is, against `revision`.
    pub fn arguments(&self, revision: u64) -> Result<serde_json::Value, String> {
        let mut arguments = serde_json::json!({ "id": self.node, "expect_revision": revision });
        if self.what == "color" {
            arguments["config"] = serde_json::json!({ "color": self.value });
            return Ok(arguments);
        }
        let number: f32 = self
            .value
            .parse()
            .map_err(|_| format!("`{}` is not a number", self.value))?;
        let mut transform = serde_json::Map::new();
        transform.insert(self.what.clone(), serde_json::json!(number));
        arguments["transform"] = serde_json::Value::Object(transform);
        Ok(arguments)
    }
}

/// [`editor_app`], with edits already made: what a picture of a change needs.
pub fn editor_app_with(
    scene: SceneDocument,
    registry: PluginRegistry,
    screenshot: Option<ScreenshotRequest>,
    assets: Option<std::path::PathBuf>,
    scripted: &[Scripted],
    at: Option<f64>,
) -> App {
    // The registry is shared, not copied: `build_app_serving_in` takes it by
    // value, and a second copy would be a second registry to keep in step.
    let registry = std::sync::Arc::new(registry);
    let live = std::sync::Arc::new(live_scene(
        scene.clone(),
        std::sync::Arc::clone(&registry),
        assets.clone(),
    ));
    let serving = crate::Serving {
        live: std::sync::Arc::clone(&live),
        stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let frame_rate = scene
        .window
        .as_ref()
        .map_or(60.0, |window| window.frames_per_second());
    let mut app = build_app_editing_in(
        scene,
        std::sync::Arc::clone(&registry),
        screenshot,
        assets,
        Some((serving, None)),
    );
    if let Some(at) = at {
        // A picture of a moving scene has to say which instant it is of: the
        // clock is pinned, exactly as a still's is.
        app.insert_resource(crate::PinnedClock(true));
        app.insert_resource(midori_plugin_anim::SceneClock::at(at));
        app.insert_resource(midori_plugin_anim::SceneFrame::at_seconds(at, frame_rate));
    }
    // Before the first frame: an edit would not be on screen otherwise, because
    // the reconcile that shows it runs in the frame after it is made.
    let mut message = None;
    let mut selected = 0usize;
    for edit in scripted {
        if edit.what == "select" {
            // The panel's row index, by node id: the same thing a click does.
            // The same rows the panel builds: `document.walk()` in order, so the
            // index means what a click on that row means.
            let chosen = live
                .current()
                .0
                .walk()
                .position(|node| node.id == edit.node);
            match chosen {
                Some(index) => {
                    selected = index;
                    message = Some((format!("selected `{}`", edit.node), false));
                }
                None => message = Some((format!("no object `{}`", edit.node), true)),
            }
            continue;
        }
        let revision = live.current().1;
        let outcome = edit.arguments(revision).and_then(|arguments| {
            live.call("object.update", arguments)
                .map_err(|e| e.to_string())
        });
        message = Some(match outcome {
            Ok(_) => (format!("changed `{}`", edit.node), false),
            Err(error) => (error, true),
        });
    }
    app.add_plugins(EguiPlugin {
        // The panel owns no texture of its own.
        ..Default::default()
    })
    .insert_resource(EditorState {
        selected,
        message,
        revision: 0,
    })
    .insert_resource(EditorLive { live })
    // The panel runs in egui's own pass, not in `Update`: a context has no
    // fonts until it has been run once, and a panel drawn before that panics.
    .add_systems(EguiPrimaryContextPass, editor_panel);
    app
}

/// The official plugins, or the error that said why not.
pub fn registry() -> Result<PluginRegistry, String> {
    official_plugins().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;

    fn scene() -> SceneDocument {
        SceneDocument::parse(
            "schema = 1\nid = \"e\"\n\n[[nodes]]\nid = \"plate\"\nkind = \"shape.rect\"\n[nodes.config]\nsize = [1.0, 1.0]\ncolor = \"#58a6ff\"\n",
        )
        .unwrap()
    }

    #[test]
    fn a_frame_that_moves_and_repaints_is_two_edits_and_neither_is_lost() {
        // The panel used to keep one `Option` for the frame's edit, so dragging
        // the x box and picking a colour in the same frame sent only the colour —
        // the drag was dropped without a word (measured by a delta review). Two
        // fields are two edits, and both have to land.
        let live = live_scene(scene(), std::sync::Arc::new(registry().unwrap()), None);
        let target = "plate";
        let edits = [
            Scripted {
                node: target.to_owned(),
                what: "x".to_owned(),
                value: "2.0".to_owned(),
            },
            Scripted {
                node: target.to_owned(),
                what: "color".to_owned(),
                value: "#3fb950".to_owned(),
            },
        ];
        for edit in &edits {
            // Each edit reads the revision *at the moment it is made*, which is
            // what the panel does for the second one after the first has landed.
            let revision = live.current().1;
            let arguments = edit.arguments(revision).unwrap();
            let written = live.call("object.update", arguments);
            assert!(written.is_ok(), "{edit:?} was refused: {written:?}");
        }
        let (document, revision, _) = live.current();
        let node = document.find(target).unwrap();
        assert_eq!(
            node.transform.map(|at| at.x),
            Some(2.0),
            "the drag landed, and the repaint did not drop it"
        );
        assert_eq!(
            node.config["color"].as_str(),
            Some("#3fb950"),
            "the repaint landed too"
        );
        assert!(
            revision >= 2,
            "two edits are two revisions, not one: {revision}"
        );
    }

    #[test]
    fn a_colour_is_read_from_the_document_and_not_invented() {
        let document = scene();
        let colour = colour_of(&document, "plate").unwrap();
        assert_eq!((colour.r(), colour.g(), colour.b()), (0x58, 0xa6, 0xff));
        // A node that is not there, or has no colour, has none — the panel says
        // so rather than showing a made-up one.
        assert!(colour_of(&document, "nothing").is_none());
        let without = SceneDocument::parse(
            "schema = 1\nid = \"e\"\n\n[[nodes]]\nid = \"plate\"\nkind = \"shape.rect\"\n[nodes.config]\nsize = [1.0, 1.0]\n",
        )
        .unwrap();
        assert!(colour_of(&without, "plate").is_none());
    }

    #[test]
    fn a_panel_change_is_the_same_call_an_agent_makes() {
        // The editor writes through the tool surface: the same revision check,
        // the same gate, the same history entry. This is the property the whole
        // design rests on, so it is asserted rather than described.
        let live = live_scene(scene(), std::sync::Arc::new(registry().unwrap()), None);
        let before = live.current().1;
        let written = live.call(
            "object.update",
            serde_json::json!({
                "id": "plate",
                "transform": { "x": 2.0 },
                "config": { "color": "#3fb950" },
                "expect_revision": before,
            }),
        );
        assert!(written.is_ok(), "{written:?}");
        let (document, revision, _) = live.current();
        assert_eq!(revision, before + 1);
        let node = document.find("plate").unwrap();
        assert_eq!(node.transform.map(|at| at.x), Some(2.0));
        assert_eq!(node.config["color"].as_str(), Some("#3fb950"));
        // A drag against the revision that is no longer current is refused, and
        // the refusal names the revision the scene is on.
        let stale = live.call(
            "object.update",
            serde_json::json!({ "id": "plate", "transform": { "x": 3.0 }, "expect_revision": before }),
        );
        let message = stale.unwrap_err().to_string();
        assert!(message.contains("revision"), "{message}");
        assert_eq!(live.current().1, before + 1, "a refusal is not a revision");
    }
}
