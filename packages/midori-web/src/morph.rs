//! The `anim.morph` nodes, resolved into the weights a model's morph
//! targets take at a clock: given a node, a time and the glb's targets, which
//! target moves by how much.
//!
//! The maths are `midori-anim-core`'s (`MorphConfig::check`,
//! `MorphTrack::value_at`, `blend`); this module is the join, and it follows
//! the native renderer's rule (`midori-anim`): a track addresses its target by
//! **name** — `target_name`, the glTF's own `extras.targetNames` entry — or by
//! `index`, spelled `#N`. The address is resolved against the mesh the model
//! draws **before** any blending, so two tracks on one target that use the two
//! spellings land in one bucket (native measured the alternative: two buckets,
//! each blended alone, the last write winning by document order). A track that
//! names a target the file does not have is skipped, not guessed: that slot
//! stays 0.
//!
//! Not read here: `state`. In native a machine's state weight scales the
//! track (`weight * by_state`); this renderer has no state machine yet, so a
//! track that names a state plays as if the state were 1. The field is kept on
//! the core's `MorphTrack` so the slice that reads machines has nothing to
//! re-parse.

#![forbid(unsafe_code)]

use crate::gltf::MorphTarget;
use midori_anim_core::MorphTrack;
use midori_scene::{SceneDocument, parse_config};
use std::collections::BTreeMap;

/// What the document says moves, parsed once.
#[derive(Debug, Clone, Default)]
pub struct Morphs {
    tracks: Vec<MorphTrack>,
}

impl Morphs {
    /// Every `anim.morph` in the document, in document order. A node whose
    /// config does not parse, or that `check` refuses, is skipped rather than
    /// failing the scene — the same rule `tracks` follows, and for the same
    /// reason: a browser that refused to draw anything over one bad track would
    /// be a worse answer than drawing the still scene. `check` refuses empty
    /// or out-of-order keys, a weight key outside 0..=1, a track that names
    /// both a target name and an index (or neither), and a negative weight.
    pub fn of(doc: &SceneDocument) -> Morphs {
        let mut tracks = Vec::new();
        for node in doc.walk() {
            if node.kind != "anim.morph" {
                continue;
            }
            let Ok(config) = parse_config::<midori_anim_core::MorphConfig>(node) else {
                continue;
            };
            if config.check(node).is_err() {
                continue;
            }
            tracks.push(MorphTrack {
                target: config.target,
                target_name: config.target_name,
                index: config.index,
                clock: config.clock,
                interpolation: config.interpolation,
                keys: config.keys,
                mode: config.mode,
                weight: config.weight,
                state: config.state,
            });
        }
        Morphs { tracks }
    }

    /// How many morph tracks the document carries.
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Whether the document carries no morph tracks at all.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// The weights of `node`'s morph targets at `at`: one per entry of
    /// `targets` (the glb's own list, in its order), 0 for a slot no track
    /// moved. Tracks on one slot are blended by weight the way the native
    /// renderer blends them; a track with no weight says nothing. A bare
    /// `f64` is seconds; `tracks::Clock` carries both clocks a track may
    /// name (`clock = "frame"` reads `at.frame`, as `tracks::clock_of`
    /// does for every other kind).
    pub fn weights_at(
        &self,
        node: &str,
        at: impl Into<crate::tracks::Clock>,
        targets: &[MorphTarget],
    ) -> Vec<f32> {
        let at = at.into();
        let mut weights = vec![0.0f32; targets.len()];
        // Resolved per track, then blended per slot. Gathering by the ADDRESS
        // instead would put a name-addressed track and an index-addressed one
        // on the same slot in two buckets — which is the bug native measured.
        let mut per_slot: BTreeMap<usize, Vec<(f64, f64)>> = BTreeMap::new();
        for track in &self.tracks {
            if track.target != node {
                continue;
            }
            // The native renderer skips a track that carries no weight (a zero
            // weight passes `check`); a negative or NaN weight never gets that
            // far because `check` refused it.
            if track.weight <= 0.0 {
                continue;
            }
            // The address is spelled the way native spells it: a name first (a
            // file may legitimately name a target `#0`), else `#index`.
            let address = track
                .target_name
                .clone()
                .or_else(|| track.index.map(|index| format!("#{index}")))
                .unwrap_or_default();
            let Some(slot) = slot_of(targets, &address) else {
                // A track that names a target the file does not have is a
                // document error the mount could not see (the names come from
                // the loaded mesh): skipped, not guessed.
                continue;
            };
            let value = track.value_at(clock_of(track.clock, &at));
            per_slot
                .entry(slot)
                .or_default()
                .push((value, track.weight));
        }
        for (slot, contributions) in per_slot {
            // `blend` normalizes before multiplying and refuses a total that
            // is not a positive finite number — a mean spelled out here would
            // have to remember all of that (`tracks` says the same).
            if let Some(value) = midori_anim_core::blend(&contributions) {
                weights[slot] = value as f32;
            }
        }
        weights
    }
}

/// The slot an address names in the file's target list: by a target's own
/// name first, then as `#N` — the order native resolves in. An index past the
/// list names nothing.
fn slot_of(targets: &[MorphTarget], address: &str) -> Option<usize> {
    targets
        .iter()
        .position(|target| target.name.as_deref() == Some(address))
        .or_else(|| {
            address
                .strip_prefix('#')
                .and_then(|index| index.parse::<usize>().ok())
                .filter(|index| *index < targets.len())
        })
}

/// Which clock a track reads: the same answer `tracks::clock_of` gives, for
/// the same reason — a track written with `clock = "frame"` reads the number
/// of the frame being drawn, not the seconds.
fn clock_of(clock: midori_anim_core::TrackClock, at: &crate::tracks::Clock) -> f64 {
    match clock {
        midori_anim_core::TrackClock::Scene => at.seconds,
        midori_anim_core::TrackClock::Frame => at.frame,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn doc(text: &str) -> SceneDocument {
        SceneDocument::from_text(text).unwrap()
    }

    /// The repository fixture's two targets: `tall` on slot 0, `wide` on 1.
    fn tall_wide() -> Vec<MorphTarget> {
        crate::gltf::read_mesh(include_bytes!("../../../scenes/anim/morph.glb"))
            .unwrap()
            .morph_targets
    }

    /// The weights `doc` gives `node`'s two targets at `t`.
    fn weights(doc: &SceneDocument, node: &str, t: f64) -> Vec<f32> {
        Morphs::of(doc).weights_at(node, t, &tall_wide())
    }

    fn close(got: &[f32], want: &[f32]) -> bool {
        got.len() == want.len() && got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9)
    }

    // The repository's own morph scene (`scenes/anim/morph.toml`): `grow`
    // drives `tall` from 0 to 1 over two seconds, once. `tall` is slot 0, so
    // a slot lookup that always answered 0 would pass this by accident — the
    // `wide` test below is the one that cannot.
    #[test]
    fn the_repository_s_morph_scene_grows_tall_from_zero_to_one() {
        let text = std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap();
        let doc = doc(&text);
        let morphs = Morphs::of(&doc);
        assert_eq!(morphs.len(), 1, "one anim.morph, on shape");
        assert!(close(&weights(&doc, "shape", 0.0), &[0.0, 0.0]));
        assert!(close(&weights(&doc, "shape", 1.0), &[0.5, 0.0]));
        assert!(close(&weights(&doc, "shape", 2.0), &[1.0, 0.0]));
        // `mode = "once"`: the last key holds past the end.
        assert!(close(&weights(&doc, "shape", 9.0), &[1.0, 0.0]));
    }

    // A morph track on the FRAME clock reads the frame, not the second: keys
    // 0 -> 2 over 60 frames. Half a second is frame 30 (weight 1.0) for the
    // same caller that passed `0.5.into()` for a seconds-clocked track; and a
    // clock whose SECONDS say 0.5 but whose FRAME says 60 reads the loop's end.
    // MUT:morph-frame-read-as-seconds — answering `at.seconds` for `Frame`
    // reds the first assertion.
    #[test]
    fn a_frame_clocked_morph_track_reads_the_frame() {
        let text = concat!(
            "schema = 1\nid = \"frame-morph\"\n\n",
            "[[nodes]]\nid = \"shape\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"morph.glb\"\n\n",
            "[[nodes]]\nid = \"grow\"\nkind = \"anim.morph\"\n[nodes.config]\n",
            "target = \"shape\"\ntarget_name = \"tall\"\nclock = \"frame\"\n",
            "keys = [[0.0, 0.0], [60.0, 1.0]]\n",
        );
        let doc = doc(&text);
        let weights =
            |at: crate::tracks::Clock| Morphs::of(&doc).weights_at("shape", at, &tall_wide());
        // Half a second at the reference 60 fps is frame 30: weight 0.5.
        assert!(
            close(&weights(0.5.into()), &[0.5, 0.0]),
            "frame 30: {:?}",
            weights(0.5.into())
        );
        // Frame 45 (a quarter of a second of seconds, but 45 frames) is 0.75.
        assert!(
            close(
                &weights(crate::tracks::Clock {
                    seconds: 0.25,
                    frame: 45.0
                }),
                &[0.75, 0.0],
            ),
            "frame 45: {:?}",
            weights(crate::tracks::Clock {
                seconds: 0.25,
                frame: 45.0
            }),
        );
        // And frame 60 with half a second of seconds reads the loop's end:
        // the frame moved it, the seconds did not.
        assert!(
            close(
                &weights(crate::tracks::Clock {
                    seconds: 0.5,
                    frame: 60.0
                }),
                &[1.0, 0.0],
            ),
            "frame 60 is the end: {:?}",
            weights(crate::tracks::Clock {
                seconds: 0.5,
                frame: 60.0
            }),
        );
    }

    // The same cube, driving `wide` — slot 1 — by name. This is the proof that
    // the slot is looked up by the name and not written to slot 0: a
    // `weights_at` that answered slot 0 for every address gives [1, 0] here.
    //
    // MUT:weights-at-slot-0 — `slot_of` answering `Some(0)` reds the
    // assertion (got [1, 0]).
    #[test]
    fn a_track_by_name_finds_slot_one_by_its_name() {
        let text = concat!(
            "schema = 1
id = \"wide\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
            "[[nodes]]
id = \"fatten\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"wide\"
keys = [[0.0, 0.0], [2.0, 1.0]]
",
        );
        let doc = doc(text);
        assert!(close(&weights(&doc, "shape", 0.0), &[0.0, 0.0]));
        assert!(
            close(&weights(&doc, "shape", 2.0), &[0.0, 1.0]),
            "wide is slot 1: {:?}",
            weights(&doc, "shape", 2.0)
        );
        // Half way, on slot 1, linear.
        assert!(close(&weights(&doc, "shape", 1.0), &[0.0, 0.5]));
    }

    // A name is matched exactly, as native matches it: `WIDE` is not `wide`,
    // and a track that spells it in another case drives nothing rather than
    // guessing at the file's intent.
    // MUT:names-case-insensitive — comparing with `eq_ignore_ascii_case` reds
    // this.
    #[test]
    fn a_name_is_matched_exactly_not_case_folded() {
        let text = concat!(
            "schema = 1\nid = \"shout\"\n\n",
            "[[nodes]]\nid = \"shape\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"morph.glb\"\n\n",
            "[[nodes]]\nid = \"bellow\"\nkind = \"anim.morph\"\n[nodes.config]\n",
            "target = \"shape\"\ntarget_name = \"WIDE\"\nkeys = [[0.0, 1.0]]\n",
        );
        let doc = doc(text);
        assert!(
            close(&weights(&doc, "shape", 0.0), &[0.0, 0.0]),
            "a name in the wrong case names nothing: {:?}",
            weights(&doc, "shape", 0.0)
        );
    }

    // The index spelling drives the same slot the name does, and a
    // name-addressed track and an index-addressed one on the same target
    // blend in ONE bucket — not two, each blended alone with the last write
    // winning by document order (the bug native measured on itself).
    //
    // MUT:morph-blend-by-address — keying `per_slot` by the address instead
    // of the resolved slot reds this (two buckets: 1.0 or 0.2, never 0.8).
    #[test]
    fn a_name_and_an_index_on_one_target_blend_in_one_bucket() {
        let text = concat!(
            "schema = 1
id = \"both\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
            "[[nodes]]
id = \"by-name\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 0.2]]
weight = 1.0

",
            "[[nodes]]
id = \"by-index\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
index = 0
keys = [[0.0, 1.0]]
weight = 3.0
",
        );
        let document = doc(text);
        assert_eq!(Morphs::of(&document).len(), 2);
        // (0.2 * 1 + 1.0 * 3) / 4 = 0.8.
        assert!(
            close(&weights(&document, "shape", 0.0), &[0.8, 0.0]),
            "one bucket, the weighted mean: {:?}",
            weights(&document, "shape", 0.0)
        );
        // And an index alone drives its own slot: index 1 is `wide`.
        let only = text.replace("index = 0", "index = 1");
        assert!(close(&weights(&doc(&only), "shape", 0.0), &[0.2, 1.0]));
    }

    // A file may legitimately name a target `#0`: the name is tried before
    // the index spelling, so here `#0` is slot 1 (the second target's name),
    // not slot 0.
    #[test]
    fn a_name_that_looks_like_an_index_is_a_name_first() {
        let targets = vec![
            MorphTarget {
                name: Some("wide".into()),
                positions: vec![],
                normals: vec![],
            },
            MorphTarget {
                name: Some("#0".into()),
                positions: vec![],
                normals: vec![],
            },
        ];
        let text = concat!(
            "schema = 1
id = \"hash\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
            "[[nodes]]
id = \"grow\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"#0\"
keys = [[0.0, 1.0]]
",
        );
        let got = Morphs::of(&doc(text)).weights_at("shape", 0.0, &targets);
        assert!(close(&got, &[0.0, 1.0]), "the name #0 is slot 1: {got:?}");
    }

    // Two tracks on one target blend by weight — the weighted mean, not the
    // first value and not a sum.
    //
    // MUT:morph-blend-first — `blend(..)` replaced by the first contribution
    // reds this (0.2, not 0.8).
    #[test]
    fn two_tracks_on_one_target_blend_by_weight() {
        let text = concat!(
            "schema = 1
id = \"mean\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
            "[[nodes]]
id = \"light\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 0.2]]
weight = 1.0

",
            "[[nodes]]
id = \"heavy\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 1.0]]
weight = 3.0
",
        );
        let doc = doc(text);
        assert_eq!(
            Morphs::of(&doc).len(),
            2,
            "two tracks on one target mount together"
        );
        assert!(
            close(&weights(&doc, "shape", 0.0), &[0.8, 0.0]),
            "(0.2 * 1 + 1.0 * 3) / 4: {:?}",
            weights(&doc, "shape", 0.0)
        );
    }

    // A track with `weight = 0` passes `check` but answers nothing, so it must
    // not dilute the track that does speak: 0.6 stays 0.6, not the mean of
    // 0.6 and 1.0.
    #[test]
    fn a_zero_weight_track_does_not_answer() {
        let text = concat!(
            "schema = 1
id = \"noweight\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
            "[[nodes]]
id = \"mute\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 1.0]]
weight = 0.0

",
            "[[nodes]]
id = \"loud\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 0.6]]
",
        );
        let document = doc(text);
        assert_eq!(Morphs::of(&document).len(), 2, "check allows weight 0");
        assert!(
            close(&weights(&document, "shape", 0.0), &[0.6, 0.0]),
            "the zero-weight track contributes nothing: {:?}",
            weights(&document, "shape", 0.0)
        );
        // And alone, it is silence: every slot 0.
        let only = text.replace(
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 0.6]]
",
            "",
        );
        assert_eq!(Morphs::of(&doc(&only)).len(), 1);
        assert!(close(&weights(&doc(&only), "shape", 0.0), &[0.0, 0.0]));
    }

    // `check` is the native mount's refusal, run here on parse: a track with
    // no keys, keys out of order, a weight key above 1, both a name and an
    // index, a negative weight, or a config that does not parse is dropped,
    // and the good track beside them stands.
    #[test]
    fn a_broken_track_is_skipped_and_the_good_one_stands() {
        let good = concat!(
            "[[nodes]]
id = \"good\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 0.25]]

",
        );
        let bad = |id: &str, config: &str| {
            format!(
                "[[nodes]]
id = \"{id}\"
kind = \"anim.morph\"
[nodes.config]
{config}

"
            )
        };
        let text = String::from(concat!(
            "schema = 1
id = \"broken\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
        )) + &bad(
            "nokeys",
            "target = \"shape\"
target_name = \"tall\"
keys = []
",
        ) + &bad(
            "disorder",
            "target = \"shape\"
target_name = \"tall\"
keys = [[1.0, 0.0], [0.0, 1.0]]
",
        ) + &bad(
            "toobig",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 1.5]]
",
        ) + &bad(
            "both",
            "target = \"shape\"
target_name = \"tall\"
index = 0
keys = [[0.0, 1.0]]
",
        ) + &bad(
            "neither",
            "target = \"shape\"
keys = [[0.0, 1.0]]
",
        ) + &bad(
            "negative",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 1.0]]
weight = -1.0
",
        ) + &bad(
            "unparsed",
            "keys = \"not a list of pairs\"
",
        ) + good;
        let doc = doc(&text);
        assert_eq!(Morphs::of(&doc).len(), 1, "only the good one survives");
        assert!(close(&weights(&doc, "shape", 0.0), &[0.25, 0.0]));
    }

    // A track that names a target the file does not have moves nothing — and
    // the answer is still one weight per target, not a shorter list, not a
    // panic. (The native mount cannot see this: the names come from the
    // loaded mesh.)
    #[test]
    fn a_name_or_index_the_file_does_not_have_leaves_every_slot_at_zero() {
        let text = concat!(
            "schema = 1
id = \"missing\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
            "[[nodes]]
id = \"short\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"short\"
keys = [[0.0, 1.0]]

",
            "[[nodes]]
id = \"far\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
index = 5
keys = [[0.0, 1.0]]
",
        );
        let doc = doc(text);
        assert_eq!(Morphs::of(&doc).len(), 2, "both parse and pass check");
        let got = weights(&doc, "shape", 0.0);
        assert_eq!(got.len(), 2, "a weight per target the file has");
        assert!(close(&got, &[0.0, 0.0]));
    }

    // A node no track names, and a model whose glb has no targets at all.
    #[test]
    fn a_node_no_track_names_has_zero_weights_per_target() {
        let text = std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap();
        let morphs = Morphs::of(&doc(&text));
        assert!(close(
            &morphs.weights_at("nobody", 1.0, &tall_wide()),
            &[0.0, 0.0]
        ));
        assert!(
            morphs.weights_at("shape", 1.0, &[]).is_empty(),
            "no targets, no weights"
        );
        // A document with no anim.morph at all.
        let plain = std::fs::read_to_string("scenes/cube.toml").unwrap();
        let morphs = Morphs::of(&doc(&plain));
        assert!(morphs.is_empty());
        assert!(close(
            &morphs.weights_at("cube", 1.0, &tall_wide()),
            &[0.0, 0.0]
        ));
    }

    // `mode` reaches the curve: a looping track wraps, a once track holds.
    #[test]
    fn a_looping_track_wraps() {
        let text = concat!(
            "schema = 1
id = \"loop\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
            "[[nodes]]
id = \"grow\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"tall\"
keys = [[0.0, 0.0], [2.0, 1.0]]
mode = \"loop\"
",
        );
        let doc = doc(text);
        assert!(
            close(&weights(&doc, "shape", 3.0), &[0.5, 0.0]),
            "3s is 1s round again"
        );
        assert!(
            close(&weights(&doc, "shape", 5.0), &[0.5, 0.0]),
            "and 5s too"
        );
    }

    // `state` is kept and NOT read (the module docs say so): a track that
    // names a machine's state plays as if the state were 1, until the slice
    // that reads machines lands and this pin changes.
    #[test]
    fn a_state_track_plays_as_if_its_state_were_one_until_machines_are_read() {
        let text = concat!(
            "schema = 1
id = \"fsm\"

",
            "[[nodes]]
id = \"shape\"
kind = \"model.gltf\"
[nodes.config]
asset = \"morph.glb\"

",
            "[[nodes]]
id = \"grow\"
kind = \"anim.morph\"
[nodes.config]
",
            "target = \"shape\"
target_name = \"tall\"
state = \"open\"
keys = [[0.0, 1.0]]
",
        );
        let doc = doc(text);
        let morphs = Morphs::of(&doc);
        assert_eq!(morphs.len(), 1, "the track parses with a state");
        assert_eq!(
            morphs.tracks[0].state.as_deref(),
            Some("open"),
            "and keeps it"
        );
        assert!(close(&weights(&doc, "shape", 0.0), &[1.0, 0.0]));
    }
}
