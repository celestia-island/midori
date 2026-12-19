//! Where the component's assets come from, kept where the host can test it.
//!
//! `boot.rs` compiles only for `wasm32-wasip2`, so a test there never runs on
//! the host. The two facts that decide whether the fetch works at all — the URL
//! the component asks for, and the packager being told to put that file beside
//! the page — live here, where `cargo test` can see them.

/// The scene, beside the page. The packager copies `scenes/cube.toml` into the
/// dist under this name (the manifest line is pinned by the test below);
/// `fetch_text` asks for it relative to the page. A page that wants another
/// scene gets one when tairitsu exposes the window's search string (only
/// `get_pathname` is there today).
pub const SCENE_URL: &str = "cube.toml";

/// The glb the default scene names, beside the page: fetched as BYTES through
/// `fetch_bytes` (a text fetch would decode every non-UTF-8 byte of the binary
/// into U+FFFD, silently). The packager already ships the whole `scenes/`
/// directory, so no manifest change is needed — pinned by the same test below.
///
/// A scene that names another glb (`scenes/cube-skin.toml` names `skin.glb`) is
/// fetched by [`glb_url_of`]: this is the fallback for a scene with no
/// `model.gltf` node at all, not the URL every scene gets.
pub const GLB_URL: &str = "cube.glb";

/// The glb a scene's `model.gltf` node names, relative to the scene.
///
/// One component draws one model, so the FIRST `model.gltf` node in document
/// order decides which file is fetched; a scene with none (or with an empty
/// `asset`) falls back to [`GLB_URL`] rather than fetching an empty URL. The
/// component's mesh lookup matches a draw by this same name, so a scene that
/// names another glb used to draw nothing at all: the fetch was pinned to
/// `cube.glb` while the frame asked for the name the document wrote.
pub fn glb_url_of(document: &midori_scene::SceneDocument) -> String {
    document
        .walk()
        .find(|node| node.kind == "model.gltf")
        .and_then(|node| node.config.get("asset"))
        .and_then(|value| value.as_str())
        .filter(|asset| !asset.is_empty())
        .unwrap_or(GLB_URL)
        .to_owned()
}

/// The crate manifest, which holds the `[package.metadata.tairitsu.assets]`
/// table that ships the scene. Read from this crate's own manifest at compile
/// time, so the test below pins what the packager will read, not a copy of it.
#[cfg(test)]
const MANIFEST: &str = include_str!("../Cargo.toml");
#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // The URL is relative to the page and names a file the packager copies
    // there. The first cut of this slice had no test on either fact: the
    // mutation seat grepped and found W4's behaviour pinned only by the
    // browser probe, so a typo in the URL or a dropped `extra-public-dirs`
    // line would have shipped green to `cargo test`.
    #[test]
    fn the_scene_url_names_a_file_in_this_crate() {
        assert!(
            !SCENE_URL.starts_with('/'),
            "the URL is relative to the page"
        );
        let on_disk = format!("scenes/{SCENE_URL}");
        assert!(
            std::path::Path::new(&on_disk).is_file(),
            "{SCENE_URL} is not in scenes/ (cwd={:?})",
            std::env::current_dir().ok()
        );
    }

    #[test]
    fn the_glb_url_names_a_file_shipped_by_the_same_dir() {
        assert!(!GLB_URL.starts_with('/'), "the URL is relative to the page");
        // The glb sits in the SAME directory the manifest ships (`scenes/`), so
        // this file is covered by the `extra-public-dirs` line — dropping it
        // fails the manifest test below, which is the assertion that actually
        // guards the shipping; this one only checks the file is there.
        assert!(
            std::path::Path::new(&format!("scenes/{GLB_URL}")).is_file(),
            "{GLB_URL} is not in scenes/ (cwd={:?})",
            std::env::current_dir().ok()
        );
    }

    // The scene document's model names this same file as its asset: the glb
    // URL, the shipped file and the scene's own reference are three spellings
    // of one name, and this test is the one that pins them together (the seat
    // measured that a scene naming another glb left every test green while the
    // component drew nothing, because the mesh lookup matches by this name).
    // MUT: glb-url-scene-mismatch — changing the scene's asset away from
    // `cube.glb` reds this.
    #[test]
    fn the_scene_s_model_names_the_glb_url() {
        let scene: toml::Value = toml::from_str(
            &std::fs::read_to_string(format!("scenes/{SCENE_URL}"))
                .expect("the scene document is in scenes/"),
        )
        .expect("the scene document parses");
        let assets: Vec<&str> = scene
            .get("nodes")
            .and_then(|n| n.as_array())
            .expect("nodes")
            .iter()
            .filter_map(|node| {
                node.get("config")
                    .and_then(|c| c.get("asset"))
                    .and_then(|a| a.as_str())
            })
            .collect();
        assert!(
            assets.contains(&GLB_URL),
            "the scene names {GLB_URL} as its model: {assets:?}"
        );
    }

    // Which glb is fetched comes from the scene, and the default scene still
    // answers GLB_URL. Without this the fetch was pinned to `cube.glb` while
    // the frame looked its mesh up by the name the document wrote, so a scene
    // naming any other file drew nothing and said nothing.
    //
    // MUT:glb-url-pinned — answering GLB_URL for every document reds the first
    // assertion; MUT:glb-url-empty-on-no-model — answering an empty string reds
    // the last one.
    #[test]
    fn the_glb_url_is_the_model_the_document_names() {
        let doc = |text: &str| {
            midori_scene::SceneDocument::from_text(text).expect("the probe document parses")
        };
        let skin = doc(concat!(
            "schema = 1\nid = \"probe\"\n\n",
            "[[nodes]]\nid = \"skin\"\nkind = \"model.gltf\"\n[nodes.config]\n",
            "asset = \"skin.glb\"\n",
        ));
        assert_eq!(glb_url_of(&skin), "skin.glb", "the document names the file");
        assert_eq!(
            glb_url_of(&doc(include_str!("../scenes/cube.toml"))),
            GLB_URL,
            "the component's own scene is still cube.glb"
        );
        // A scene with no model, and a model with an empty asset, both fall
        // back to the constant instead of asking the page for "".
        let lamp = doc(concat!(
            "schema = 1\nid = \"lamp\"\n\n",
            "[[nodes]]\nid = \"sun\"\nkind = \"light.directional\"\n",
        ));
        assert_eq!(glb_url_of(&lamp), GLB_URL);
        let blank = doc(concat!(
            "schema = 1\nid = \"blank\"\n\n",
            "[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"\"\n",
        ));
        assert_eq!(glb_url_of(&blank), GLB_URL);
    }

    #[test]
    fn the_manifest_tells_the_packager_to_ship_the_scenes() {
        // Parsed, not searched: the first cut looked for the line anywhere in the
        // file, so commenting it out — the one thing this test is for — kept it
        // green (the seam seat measured that).
        let manifest: toml::Value = toml::from_str(MANIFEST).expect("the manifest parses");
        let dirs = manifest
            .get("package")
            .and_then(|p| p.get("metadata"))
            .and_then(|m| m.get("tairitsu"))
            .and_then(|t| t.get("assets"))
            .and_then(|a| a.get("extra-public-dirs"))
            .and_then(|d| d.as_array())
            .expect("package.metadata.tairitsu.assets.extra-public-dirs");
        assert!(
            dirs.iter().any(|d| d.as_str() == Some("scenes")),
            "without it the packager leaves cube.toml out of the dist and the fetch 404s"
        );
    }
}
