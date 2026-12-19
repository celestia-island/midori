//! The `anim.track` / `anim.vector` nodes, resolved into a lookup the draw
//! list can ask: given a node id and a clock, where is it?
//!
//! The maths are `midori-anim-core`'s. This module is the join: it parses the
//! track nodes out of the document once, and answers `position_of` for the
//! frame being built. Until this existed the web renderer answered `None` for
//! every node — the clock was 0 and no curve was read, which is why a scene
//! with a track drew its first key and never moved.

#![forbid(unsafe_code)]

use midori_anim_core::{
    Axis, Interpolation, Mode, Property, TrackClock, TrackConfig, at_time_with,
};
use midori_scene::{SceneDocument, parse_config};

/// One track, ready to be read at a time.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone)]
pub struct Track {
    pub target: String,
    pub property: Property,
    pub axis: Axis,
    pub interpolation: Interpolation,
    pub mode: Mode,
    pub clock: TrackClock,
    pub keys: Vec<[f64; 2]>,
    pub weight: f64,
}

/// Where a node stands without any track, per axis.
///
/// A track that moves one axis must not zero the other two: `scene::frame`
/// replaces the whole translation with what `position_of` answers, so a `[x, 0,
/// 0]` answer for a node placed at `y = 1.4` would drop it onto the ground. The
/// still position is the base, and only the tracked axes are overwritten.
#[derive(Debug, Clone, Copy, Default)]
struct Base {
    position: [f64; 3],
}

/// What the document says moves, parsed once.
#[derive(Debug, Clone, Default)]
pub struct Tracks {
    tracks: Vec<Track>,
    bases: std::collections::BTreeMap<String, Base>,
}

impl Tracks {
    /// Every `anim.track` in the document, in document order. A node whose
    /// config does not parse is skipped rather than failing the scene: the
    /// native renderer refuses it at mount time, and a browser that refused to
    /// draw anything over one bad track would be a worse answer than drawing
    /// the still scene.
    pub fn of(doc: &SceneDocument) -> Tracks {
        let mut tracks = Vec::new();
        let mut bases = std::collections::BTreeMap::new();
        for node in doc.walk() {
            if let Some(transform) = node.transform.as_ref() {
                bases.insert(
                    node.id.clone(),
                    Base {
                        position: [transform.x as f64, transform.y as f64, transform.z as f64],
                    },
                );
            }
            if node.kind != "anim.track" {
                continue;
            }
            let Ok(config) = parse_config::<TrackConfig>(node) else {
                continue;
            };
            tracks.push(Track {
                target: config.target,
                property: config.property,
                axis: config.axis,
                interpolation: config.interpolation,
                mode: config.mode,
                clock: config.clock,
                keys: config.keys,
                weight: config.weight,
            });
        }
        Tracks { tracks, bases }
    }

    /// How many tracks the document carries.
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Whether the document carries no tracks at all.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Where `node` is at `seconds`, from the tracks that move its translation.
    ///
    /// Tracks on the same node and axis are **blended** the way the native
    /// renderer blends them: the weighted mean of what each says, so half
    /// walking and half running is a real answer rather than whichever track
    /// came first. A track with no keys says nothing.
    pub fn position_at(&self, node: &str, seconds: f64) -> Option<[f64; 3]> {
        let base = self.bases.get(node).map(|b| b.position).unwrap_or([0.0; 3]);
        let axes = [Axis::X, Axis::Y, Axis::Z];
        let mut out = base;
        let mut any = false;
        for (index, axis) in axes.iter().enumerate() {
            if let Some(value) = self.blend(node, Property::Position, *axis, seconds) {
                out[index] = value;
                any = true;
            }
        }
        // No track moves this node's translation: `None`, so `scene::frame` keeps
        // the transform the dispatcher read from `[nodes.transform]`.
        any.then_some(out)
    }

    /// The blended value one property and axis hold at `seconds`, if any track
    /// moves it.
    fn blend(&self, node: &str, property: Property, axis: Axis, seconds: f64) -> Option<f64> {
        let mut weighted = 0.0;
        let mut total = 0.0;
        let mut any = false;
        for track in &self.tracks {
            if track.target != node || track.property != property || track.axis != axis {
                continue;
            }
            let t = clock_of(track.clock, seconds);
            let value = at_time_with(&track.keys, track.mode, track.interpolation, t);
            weighted += value * track.weight;
            total += track.weight;
            any = true;
        }
        (any && total != 0.0).then(|| weighted / total)
    }
}

/// Which clock a track reads.
///
/// `Scene` is elapsed scene seconds — the normal choice. `Frame` is rendered
/// frame numbers, which this renderer does not carry yet (it has one clock, the
/// one the caller passes in), so a `Frame` track is read on the same arrow:
/// wrong for a frame-dependent reference animation, right for everything else,
/// and honest about which of the two it is. A slice that grows a frame counter
/// splits them here.
fn clock_of(clock: TrackClock, seconds: f64) -> f64 {
    match clock {
        TrackClock::Scene => seconds,
        TrackClock::Frame => seconds,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn doc(text: &str) -> SceneDocument {
        SceneDocument::from_text(text).unwrap()
    }

    // The repository's own sway scene: a cube moved along x by one
    // `anim.track`, keys at -1.5 -> 1.5 -> -1.5 over four seconds, looping.
    // Reading it is what the web renderer could not do before this slice — the
    // lookup answered `None` and every frame was the first key.
    #[test]
    fn the_repository_s_sway_scene_moves_its_cube_along_x() {
        let text = std::fs::read_to_string("../../scenes/anim/sway.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 1, "sway carries one anim.track");
        let start = tracks
            .position_at("left", 0.0)
            .expect("the track moves left");
        assert!((start[0] - -1.5).abs() < 1e-9, "at 0s: {start:?}");
        let middle = tracks.position_at("left", 2.0).expect("and at 2s");
        assert!((middle[0] - 1.5).abs() < 1e-9, "at 2s: {middle:?}");
    }

    // The clock has to reach the curve: the same track read at two times gives
    // two answers. A renderer that passed 0 for every frame would pass the
    // first assertion above and fail this one.
    #[test]
    fn the_clock_reaches_the_curve() {
        let text = std::fs::read_to_string("../../scenes/anim/sway.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        let at = |t| tracks.position_at("left", t).map(|p| p[0]);
        let a = at(0.5).unwrap();
        let b = at(1.5).unwrap();
        assert!((a - b).abs() > 0.1, "0.5s {a} and 1.5s {b} must differ");
    }

    // `mode = "loop"` wraps: the third second is not past the end, it is the
    // curve again. Linear keys -1.5, 1.5, -1.5 over 4s read at 5s are the same
    // as at 1s.
    #[test]
    fn a_looping_track_wraps() {
        let text = std::fs::read_to_string("../../scenes/anim/sway.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        let at = |t| tracks.position_at("left", t).map(|p| p[0]).unwrap();
        assert!((at(5.0) - at(1.0)).abs() < 1e-9, "5s wraps to 1s");
    }

    // A track that moves one axis must not zero the other two. `scene::frame`
    // replaces the whole translation with what `position_of` answers, so a
    // `[x, 0, 0]` answer for a node placed at y = 1.4 drops it onto the ground —
    // measured while wiring this: the first cut answered `[x, 0, 0]` and the
    // cube fell to y = 0 the moment a track moved its x.
    #[test]
    fn a_track_that_moves_one_axis_keeps_the_other_two() {
        let text = concat!(
            "schema = 1\nid = \"axis\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\n",
            "x = 0.0\ny = 1.4\nz = -3.0\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"slide\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 2.5]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let at = tracks.position_at("box", 0.0).expect("the track moves x");
        assert!((at[0] - 2.5).abs() < 1e-9, "x comes from the track: {at:?}");
        // The transform is `f32` in the document and `f64` here, so the base is
        // the f32 spelling of 1.4 rather than the decimal: 1.399999976158142.
        assert!((at[1] - 1.4).abs() < 1e-6, "y stays: {at:?}");
        assert!((at[2] - -3.0).abs() < 1e-6, "z stays: {at:?}");
    }

    // A node no track names is still where the document put it.
    #[test]
    fn an_untracked_node_has_no_track_answer() {
        let text = std::fs::read_to_string("../../scenes/anim/sway.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.position_at("nobody", 1.0), None);
    }

    // Two tracks on one axis blend by weight, which is what the native renderer
    // does. Half at -1.5 and half at 1.5 is 0, not whichever came first.
    #[test]
    fn two_tracks_on_one_axis_blend_by_weight() {
        let text = concat!(
            "schema = 1\nid = \"blend\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, -1.5]]\nweight = 1.0\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 1.5]]\nweight = 1.0\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 2);
        let x = tracks.position_at("box", 0.0).expect("both move it")[0];
        assert!(x.abs() < 1e-9, "the blend of -1.5 and 1.5 is 0, got {x}");
    }

    // A track whose config does not parse is skipped, not fatal: a browser that
    // refused to draw anything over one bad track would be a worse answer than
    // drawing the still scene.
    #[test]
    fn a_broken_track_is_skipped() {
        let text = concat!(
            "schema = 1\nid = \"bad\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"broken\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "keys = \"not a list of pairs\"\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 0, "the broken one is dropped");
    }
}
