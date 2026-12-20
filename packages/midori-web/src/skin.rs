//! The skin's palette: one matrix per joint — its global transform times its
//! inverse bind matrix — at a pose.
//!
//! `gltf` reads what the file says (the node tree, the joint list, the inverse
//! bind matrices); `gl` uploads what a draw needs; `glsl` weights each vertex by
//! its four joint slots. This module is the join between the file and the draw,
//! and it is the whole of the CPU side of skinning:
//!
//! ```text
//! joint_matrix[k] = global(joints[k]) * inverseBindMatrices[k]
//! global(n)       = global(n.parent) * local(n)
//! local(n)        = posed_matrix(n.translation, n.rotation, n.scale, pose_of(key))
//! ```
//!
//! # What poses a joint
//!
//! A joint is addressed by the glTF node's own **name** (`nodes[joints[k]].name`),
//! or by `#<node index>` — the node's own position in the file's node list —
//! when the file names none. That is the key `tracks::Tracks::pose_at_joint`
//! answers by and the key `gltf` gives a clip's channel (whose unnamed target
//! is spelled the same way), so `boot` hands `pose_of` the join of the two
//! (`clip::joint_pose`) and the palette moves at the clock the document's tracks
//! and clip run at.
//!
//! Two things can pose a joint: the document's own tracks, through
//! `Tracks::pose_at_joint` (a web-only capability — native's anim plugin
//! refuses an `anim.track` whose `target` is not a mounted document node, and a
//! glb joint is not one), and the file's own glTF clip, through
//! `clip::Playback` when the model node writes `animation = "<clip>"` (the key
//! native's model plugin reads). Where both speak for one part of a joint the
//! clip wins; a part neither names leaves the joint at the file's bind pose.
//! `scenes/cube-skin.toml` is the track shape and `scenes/clip-skin.toml` the
//! clip shape; the tests here supply the pose by hand.
//!
//! # Cost
//!
//! One palette per draw: one `posed_matrix` for every node of the file's tree
//! (`node_globals`, so a clip-driven ancestor carries its descendants), then
//! `joints.len()` world × inverse-bind products — recomputed each frame and
//! uploaded to `u_joints` (at most `gltf::MAX_JOINTS`).

#![forbid(unsafe_code)]

use crate::gltf::{Node, Skin};
use crate::math::Mat4;
use crate::tracks::Pose;

/// A file's skin, ready to answer palettes. `None` for a glb with no skin —
/// then every palette is empty and the shader leaves the vertex where it is.
#[derive(Debug, Clone, Default)]
pub struct Skinning {
    skin: Option<Skin>,
}

impl Skinning {
    /// Wrap what `gltf::read_glb` found: `Some` for a skinned file.
    pub fn of(skin: Option<Skin>) -> Skinning {
        Skinning { skin }
    }

    /// Whether the file has no skin at all.
    pub fn is_empty(&self) -> bool {
        self.skin.is_none()
    }

    /// How many joints the skin has (0 for none) — the palette's length.
    pub fn len(&self) -> usize {
        self.skin.as_ref().map_or(0, |skin| skin.joints.len())
    }

    /// The palette at a pose: `joint_matrix[k]` for every joint, in the file's
    /// joint order, column-major as `uniformMatrix4fv` takes it. Empty when
    /// the file has no skin.
    pub fn palette(&self, pose_of: &dyn Fn(&str) -> Pose) -> Vec<[[f32; 4]; 4]> {
        match &self.skin {
            Some(skin) => joint_matrices(skin, pose_of)
                .into_iter()
                .map(|matrix| matrix.0)
                .collect(),
            None => Vec::new(),
        }
    }
}

/// The key a glb node's pose is asked by: the node's name, or `#<node index>`
/// for a node the file does not name. The node index is what a clip channel's
/// unnamed target spells too (`gltf::read_animations`), so a clip reaches an
/// unnamed joint without a translation layer — and because the index is the
/// NODE's, a palette whose `joints` order differs from the node order still
/// asks by each joint's own node (measured by the seat that found `#<slot>`
/// here breaking exactly that file).
pub fn node_key(nodes: &[Node], index: usize) -> String {
    match nodes.get(index).and_then(|node| node.name.as_deref()) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => format!("#{index}"),
    }
}

/// The key a joint's pose is asked by — its node's [`node_key`].
pub(crate) fn joint_key(skin: &Skin, slot: usize) -> String {
    node_key(&skin.nodes, skin.joints[slot])
}

/// Every node's world matrix at `pose_of`: `global(n) = global(parent) *
/// local(n)`, where `local(n)` is the file's own transform with the parts the
/// pose speaks for replaced.
///
/// The palette (`joint_matrices`) and a clip's model matrix (`clip::model_matrix`)
/// both compose the SAME tree, and both ask `pose_of` for every node — a clip
/// drives any node, so a non-joint parent of a joint moves it too.
pub fn node_globals(nodes: &[Node], pose_of: &dyn Fn(&str) -> Pose) -> Vec<Mat4> {
    let locals: Vec<Mat4> = nodes
        .iter()
        .enumerate()
        .map(|(index, node)| node.local.posed(&pose_of(&node_key(nodes, index))))
        .collect();
    let parent = parents(nodes);
    let mut globals: Vec<Option<Mat4>> = vec![None; nodes.len()];
    for index in 0..nodes.len() {
        global(index, &parent, &locals, &mut globals, 0);
    }
    globals
        .into_iter()
        .map(|matrix| matrix.unwrap_or(Mat4::IDENTITY))
        .collect()
}

/// Every joint's matrix at a pose: `global(joints[k]) * inverseBindMatrices[k]`,
/// in the file's joint order. `pose_of` is asked for EVERY node's key
/// (`node_key`), not only the joints', because a clip moves non-joint nodes of
/// the tree too and a joint below one moves with it.
pub fn joint_matrices(skin: &Skin, pose_of: &dyn Fn(&str) -> Pose) -> Vec<Mat4> {
    let globals = node_globals(&skin.nodes, pose_of);
    skin.joints
        .iter()
        .zip(&skin.inverse_bind_matrices)
        .map(|(&node, inverse_bind)| {
            globals
                .get(node)
                .copied()
                .unwrap_or(Mat4::IDENTITY)
                .mul(inverse_bind)
        })
        .collect()
}

/// Each node's parent, derived from the children lists: glTF writes a node's
/// children, never its parent.
fn parents(nodes: &[Node]) -> Vec<Option<usize>> {
    let mut parent = vec![None; nodes.len()];
    for (index, node) in nodes.iter().enumerate() {
        for &child in &node.children {
            if child < parent.len() && child != index {
                parent[child] = Some(index);
            }
        }
    }
    parent
}

/// The world matrix of node `index`: its parent's world times its own local.
///
/// Memoised in `out`, and depth-limited: a file whose `children` loop (not a
/// shape glTF allows, and a file `gltf` does not refute) stops at one past the
/// node count instead of recursing forever.
fn global(
    index: usize,
    parent: &[Option<usize>],
    locals: &[Mat4],
    out: &mut [Option<Mat4>],
    depth: usize,
) -> Mat4 {
    if let Some(matrix) = out[index] {
        return matrix;
    }
    let matrix = match parent[index] {
        Some(up) if depth < locals.len() => {
            global(up, parent, locals, out, depth + 1).mul(&locals[index])
        }
        _ => locals[index],
    };
    out[index] = Some(matrix);
    matrix
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::gltf::{Local, Node};
    use std::f64::consts::FRAC_PI_2;

    /// The repository's skin fixture: two joints in a chain, arm-a at
    /// (0,1,0) and its child arm-b at (1,0,0).
    fn fixture() -> Skin {
        crate::gltf::read_glb(include_bytes!("../scenes/skin.glb"))
            .unwrap()
            .skin
            .unwrap()
    }

    fn still(_: &str) -> Pose {
        Pose::STILL
    }

    /// The pose a document would answer for one joint; every other key is
    /// still.
    fn posed(joint: &'static str, pose: Pose) -> impl Fn(&str) -> Pose {
        move |key| if key == joint { pose } else { Pose::STILL }
    }

    fn node(name: Option<&str>) -> Node {
        Node {
            name: name.map(str::to_owned),
            children: Vec::new(),
            local: Local::Trs {
                translation: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
            },
        }
    }

    fn translated(x: f32, y: f32, z: f32) -> Mat4 {
        Mat4::trs([x, y, z], [0.0, 0.0, 0.0, 1.0], [1.0; 3])
    }

    /// Where a matrix sends a point, the check that reads a palette the way
    /// the vertex stage does (a weighted matrix times a position).
    fn apply(matrix: &Mat4, point: [f32; 3]) -> [f32; 3] {
        let mut out = [0.0f32; 3];
        for (row, value) in out.iter_mut().enumerate() {
            *value = matrix.0[0][row] * point[0]
                + matrix.0[1][row] * point[1]
                + matrix.0[2][row] * point[2]
                + matrix.0[3][row];
        }
        out
    }

    fn close(got: &Mat4, want: &Mat4) -> bool {
        got.0
            .iter()
            .zip(want.0.iter())
            .all(|(a, b)| a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 1e-5))
    }

    fn assert_matrix(got: &Mat4, want: &Mat4, what: &str) {
        assert!(close(got, want), "{what}: got {got:?}, want {want:?}");
    }

    fn turn_z(angle: f64) -> Pose {
        Pose {
            rotate: Some([0.0, 0.0, angle]),
            ..Pose::STILL
        }
    }

    // A bind pose is a skin that leaves every vertex where the mesh put it:
    // each joint's world cancels its own inverse bind. The guard is that the
    // fixture's inverse binds are not the identity, so "world times inverse
    // bind" and "world alone" are different answers here.
    #[test]
    fn the_fixture_s_rest_pose_puts_every_joint_back_where_it_binds() {
        let skin = fixture();
        let palette = joint_matrices(&skin, &still);
        assert_eq!(palette.len(), 2, "one matrix a joint");
        assert_matrix(&palette[0], &Mat4::IDENTITY, "arm-a at rest");
        assert_matrix(&palette[1], &Mat4::IDENTITY, "arm-b at rest");
        assert!(
            skin.inverse_bind_matrices[0] != Mat4::IDENTITY
                && skin.inverse_bind_matrices[1] != Mat4::IDENTITY,
            "the fixture's inverse binds have to be non-identity, or a palette \
             that forgot them would answer the same matrices"
        );
    }

    // The whole product, against numbers worked out by hand: arm-b turned a
    // quarter about its own origin. Its world becomes a turn about (1,1,0) and
    // its inverse bind takes (1,1,0) to the origin, so the palette is a turn
    // about (2,0,0) — and a vertex at (2,1,0) lands on (1,2,0).
    //
    // MUT:joint-ibm-dropped — returning the world alone (no inverse bind)
    // reds the second matrix and the point.
    // MUT:joint-local-not-world — composing only the joint's own local matrix
    // reds it too (arm-b's local is a translation, not a turn).
    #[test]
    fn a_turned_joint_moves_its_vertices_by_its_world_times_its_inverse_bind() {
        let skin = fixture();
        let palette = joint_matrices(&skin, &posed("arm-b", turn_z(FRAC_PI_2)));
        assert_matrix(&palette[0], &Mat4::IDENTITY, "the joint no pose moved");
        let want = Mat4([
            [0.0, 1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [2.0, 0.0, 0.0, 1.0],
        ]);
        assert_matrix(&palette[1], &want, "arm-b turned a quarter about z");
        let moved = apply(&palette[1], [2.0, 1.0, 0.0]);
        assert!(
            (moved[0] - 1.0).abs() < 1e-4 && (moved[1] - 2.0).abs() < 1e-4 && moved[2].abs() < 1e-5,
            "a vertex at (2,1,0) lands on (1,2,0): {moved:?}"
        );
    }

    // A joint's world is composed down the file's node tree: turning the PARENT
    // turns the child with it. arm-a's turn is a rigid motion of both joints
    // (the child's local is a pure translation), so both palettes are the same
    // matrix — which is exactly what a missing parent chain cannot produce.
    //
    // MUT:joint-parent-chain-dropped — composing arm-b from its own local
    // matrix alone answers T(0,-1,0) here, not the parent's turn.
    #[test]
    fn a_joint_s_turn_carries_the_child_joint() {
        let skin = fixture();
        let palette = joint_matrices(&skin, &posed("arm-a", turn_z(FRAC_PI_2)));
        let want = Mat4([
            [0.0, 1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0, 1.0],
        ]);
        assert_matrix(&palette[0], &want, "arm-a");
        assert_matrix(&palette[1], &want, "arm-b, carried by its parent's turn");
        let moved = apply(&palette[1], [2.0, 0.0, 0.0]);
        assert!(
            (moved[0] - 1.0).abs() < 1e-4 && (moved[1] - 3.0).abs() < 1e-4,
            "a vertex at (2,0,0) lands on (1,3,0): {moved:?}"
        );
    }

    // A translation pose replaces the joint's own translation; the child's
    // translation is measured from the moved parent, so arm-b's world moves
    // from (1,1,0) to (3,1,0) and its palette — inverse bind included — is a
    // +2 shift. The joint the pose did NOT name stays exactly where it was.
    //
    // MUT:joint-poses-crossed — applying every pose to every joint reds the
    // first assertion (arm-a would move too).
    #[test]
    fn a_translation_pose_moves_the_joint_it_names_and_nothing_else() {
        let skin = fixture();
        let palette = joint_matrices(
            &skin,
            &posed(
                "arm-b",
                Pose {
                    position: Some([3.0, 0.0, 0.0]),
                    ..Pose::STILL
                },
            ),
        );
        assert_matrix(&palette[0], &Mat4::IDENTITY, "arm-a is where it was");
        assert_matrix(
            &palette[1],
            &translated(2.0, 0.0, 0.0),
            "arm-b moved from x=1 to x=3, which is +2 on its bind",
        );
    }

    // A scale pose scales the joint's own space: the world's linear part is the
    // scale and the joint's bind origin is the point it scales about. A palette
    // that dropped pose.scale would answer the identity here.
    //
    // MUT:joint-scale-dropped — pose.scale ignored reds this.
    #[test]
    fn a_scale_pose_scales_the_joint_about_its_bind_origin() {
        let skin = fixture();
        let palette = joint_matrices(
            &skin,
            &posed(
                "arm-b",
                Pose {
                    scale: Some([3.0, 1.0, 1.0]),
                    ..Pose::STILL
                },
            ),
        );
        let want = Mat4([
            [3.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [-2.0, 0.0, 0.0, 1.0],
        ]);
        assert_matrix(&palette[1], &want, "arm-b stretched three times in x");
        let moved = apply(&palette[1], [2.0, 1.0, 0.0]);
        assert!(
            (moved[0] - 4.0).abs() < 1e-4 && (moved[1] - 1.0).abs() < 1e-4,
            "a vertex at (2,1,0) lands on (4,1,0): {moved:?}"
        );
    }

    // An anim.rotation answer arrives as a whole orientation (pose.rotate is
    // the Euler form): both spell the same quarter turn, and the orientation
    // branch is not ignored.
    //
    // MUT:joint-orientation-ignored — dropping the pose.orientation branch
    // reds this.
    #[test]
    fn an_orientation_pose_is_the_same_turn_as_an_euler_one() {
        let skin = fixture();
        let euler = joint_matrices(&skin, &posed("arm-a", turn_z(FRAC_PI_2)));
        let half = std::f64::consts::FRAC_1_SQRT_2;
        let quaternion = joint_matrices(
            &skin,
            &posed(
                "arm-a",
                Pose {
                    orientation: Some([0.0, 0.0, half, half]),
                    ..Pose::STILL
                },
            ),
        );
        assert_matrix(&quaternion[0], &euler[0], "the same quarter turn");
        assert!(
            !close(&quaternion[0], &Mat4::IDENTITY),
            "and a turn, not the joint left still"
        );
    }

    // A joint the file does not name is addressed by its slot, spelled #N —
    // the same way morph addresses an unnamed target. A node named with the
    // empty string is unnamed too.
    #[test]
    fn an_unnamed_joint_is_addressed_by_its_slot() {
        let skin = Skin {
            joints: vec![0, 1],
            inverse_bind_matrices: vec![Mat4::IDENTITY; 2],
            nodes: vec![node(Some("")), node(None)],
        };
        let asked = std::cell::RefCell::new(Vec::new());
        let palette = joint_matrices(&skin, &|key| {
            asked.borrow_mut().push(key.to_owned());
            Pose::STILL
        });
        assert_eq!(palette.len(), 2);
        assert_eq!(
            asked.into_inner(),
            vec!["#0".to_owned(), "#1".to_owned()],
            "a joint with no name is asked by its slot"
        );
    }

    // Every node of the file's tree is asked by its glTF node name, in the
    // tree's order: a joint's answer is the document track's string, and a
    // non-joint node's is the clip's — a clip drives any node, so the palette's
    // walk has to visit a non-joint parent a joint hangs under too.
    //
    // MUT:palette-asks-joints-only — asking the pose only for the joint slots
    // reds the asked list (a non-joint ancestor would keep its file transform
    // while a clip moved it).
    #[test]
    fn the_node_key_is_the_gltf_node_s_name() {
        let skin = fixture();
        let asked = std::cell::RefCell::new(Vec::new());
        joint_matrices(&skin, &|key| {
            asked.borrow_mut().push(key.to_owned());
            Pose::STILL
        });
        assert_eq!(
            asked.into_inner(),
            vec![
                "rig".to_owned(),
                "arm-a".to_owned(),
                "arm-b".to_owned(),
                "body".to_owned()
            ],
            "one question a node, in the file's order"
        );
        assert_eq!(joint_key(&skin, 0), "arm-a");
        assert_eq!(joint_key(&skin, 1), "arm-b");
    }

    // A node written as a matrix has no TRS to override, so a pose leaves it
    // where the file put it.
    #[test]
    fn a_node_written_as_a_matrix_ignores_a_pose() {
        let skin = Skin {
            joints: vec![0],
            inverse_bind_matrices: vec![Mat4::IDENTITY],
            nodes: vec![Node {
                name: Some("m".to_owned()),
                children: Vec::new(),
                local: Local::Matrix(translated(2.0, 0.0, 0.0)),
            }],
        };
        let palette = joint_matrices(
            &skin,
            &posed(
                "m",
                Pose {
                    position: Some([9.0, 9.0, 9.0]),
                    ..Pose::STILL
                },
            ),
        );
        assert_matrix(
            &palette[0],
            &translated(2.0, 0.0, 0.0),
            "the file's matrix stands",
        );
    }

    // The palette is in the file's JOINT order (skin.joints), not in node
    // order: a walk over the node list would answer slot 0 for node 0.
    //
    // MUT:palette-in-node-order — walking nodes instead of joints reds this.
    #[test]
    fn the_palette_follows_the_file_s_joint_order_not_the_node_order() {
        let mut far = node(Some("far"));
        far.local = Local::Trs {
            translation: [5.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
        };
        let skin = Skin {
            joints: vec![1, 0],
            inverse_bind_matrices: vec![Mat4::IDENTITY; 2],
            nodes: vec![node(Some("here")), far],
        };
        let palette = joint_matrices(&skin, &still);
        assert_matrix(&palette[0], &translated(5.0, 0.0, 0.0), "slot 0 is node 1");
        assert_matrix(&palette[1], &Mat4::IDENTITY, "slot 1 is node 0");
    }

    // glTF does not allow a node tree to loop, and gltf does not refute one;
    // the walk stops instead of recursing forever. (A hang here would take the
    // page with it, so the test is also the negative control.)
    #[test]
    fn a_looping_node_tree_stops_instead_of_recursing_forever() {
        let mut first = node(Some("a"));
        first.children = vec![1];
        let mut second = node(Some("b"));
        second.children = vec![0];
        let skin = Skin {
            joints: vec![0],
            inverse_bind_matrices: vec![Mat4::IDENTITY],
            nodes: vec![first, second],
        };
        let palette = joint_matrices(&skin, &still);
        assert_eq!(palette.len(), 1);
        assert!(
            palette[0].0.iter().flatten().all(|value| value.is_finite()),
            "{:?}",
            palette[0]
        );
    }

    // A glb with no skin answers no palette at all: an empty list for the draw,
    // which gl turns into the identity at slot 0.
    #[test]
    fn a_file_with_no_skin_answers_an_empty_palette() {
        let bare = Skinning::of(None);
        assert!(bare.is_empty());
        assert_eq!(bare.len(), 0);
        assert!(bare.palette(&still).is_empty());
        let skinned = Skinning::of(Some(fixture()));
        assert!(!skinned.is_empty());
        assert_eq!(skinned.len(), 2);
        let palette = skinned.palette(&still);
        assert_eq!(palette, vec![Mat4::IDENTITY.0; 2], "at the bind pose");
    }
}
