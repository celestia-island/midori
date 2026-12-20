//! Where the component's assets come from, kept where the host can test it.
//!
//! `boot.rs` compiles only for `wasm32-wasip2`, so a test there never runs on
//! the host. The two facts that decide whether the fetch works at all — the URL
//! the component asks for, and the packager being told to put that file beside
//! the page — live here, where `cargo test` can see them.

/// The scene, beside the page. The packager copies `scenes/cube.toml` into the
/// dist under this name (the manifest line is pinned by the test below);
/// `boot`'s `ResourceContext` asks for it relative to the page. A page that wants another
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

/// The glb a scene's `model.gltf` nodes name, relative to the scene — or the
/// reason this component cannot draw the document as written.
///
/// One component uploads ONE mesh, under the name its draws are matched by, so:
///
/// - no `model.gltf` node: [`GLB_URL`] (nothing asks for another file);
/// - a model naming no `asset`: an error, because the frame asks for the empty
///   name while nothing was uploaded under it, and the model would vanish;
/// - every model naming the SAME file: that file;
/// - two models naming different files: an error, because only one of them
///   could be fetched and the other would disappear with nothing said.
///
/// Native's model plugin draws what each node names. This component's
/// single-mesh limit is why a document beyond it is refused on `data-error`
/// instead of half drawn.
pub fn glb_url_of(document: &midori_scene::SceneDocument) -> Result<String, String> {
    let mut named: Vec<String> = Vec::new();
    for node in document.walk() {
        if node.kind != "model.gltf" {
            continue;
        }
        let asset = node
            .config
            .get("asset")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if asset.is_empty() {
            return Err(format!(
                "model.gltf `{}` names no asset, so there is no file to fetch",
                node.id
            ));
        }
        if let Some(first) = named.first()
            && first != asset
        {
            return Err(format!(
                "two model.gltf nodes name different glb files ({first} and {asset}), and this component uploads one mesh"
            ));
        }
        named.push(asset.to_owned());
    }
    Ok(named.first().cloned().unwrap_or_else(|| GLB_URL.to_owned()))
}

/// The URL an external image's `uri` names, resolved against the glb's own
/// directory: the directory part of `glb_url` (everything up to and including
/// its last `/`) followed by `uri`. A glb fetched as a bare file name
/// (`cube.glb`) has no directory, so `uri` is already the page-relative path
/// the glb itself is relative to.
///
/// `uri` is the checked relative path `gltf` recorded (no absolute path, no
/// `..` segment, no scheme), so joining is the whole resolution: a glb at
/// `glb/cube.glb` naming `albedo.png` fetches `glb/albedo.png`, and one at
/// `cube.glb` fetches `albedo.png`.
///
/// The answer is CANONICAL, not a raw concatenation: `.`/`./` segments drop and
/// repeated slashes fold, because a glTF may legitimately write `./albedo.png`
/// and a page hook (`resource-rewrite`/`resource-provide`) keys on the URL it
/// was told; two spellings of one file would otherwise be two keys. A `..`
/// never reaches here (the glTF reader refused it by name).
//
// MUT:external-url-uri-only — returning `uri` alone reds the three dir cases
// below; MUT:external-url-drops-slash — slicing up to `at` instead of past
// it reds `glb/albedo.png` as `glbalbedo.png`; MUT:external-url-not-folded —
// skipping the fold reds `glb/./albedo.png` and `glb//albedo.png`.
pub fn external_url_of(glb_url: &str, uri: &str) -> String {
    let joined = match glb_url.rfind('/') {
        Some(at) => format!("{}{uri}", &glb_url[..=at]),
        None => uri.to_owned(),
    };
    let mut folded = String::with_capacity(joined.len());
    for segment in joined.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if !folded.is_empty() {
            folded.push('/');
        }
        folded.push_str(segment);
    }
    folded
}

/// The crate manifest, which holds the `[package.metadata.tairitsu.assets]`
/// table that ships the scene. Read from this crate's own manifest at compile
/// time, so the test below pins what the packager will read, not a copy of it.
#[cfg(test)]
const MANIFEST: &str = include_str!("../Cargo.toml");
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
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
    // the no-model one.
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
        assert_eq!(
            glb_url_of(&skin).as_deref(),
            Ok("skin.glb"),
            "the document names the file"
        );
        assert_eq!(
            glb_url_of(&doc(include_str!("../scenes/cube.toml"))).as_deref(),
            Ok(GLB_URL),
            "the component's own scene is still cube.glb"
        );
        // No model at all: the constant, because nothing asks for another file
        // and the frame carries no draw that would need one.
        let lamp = doc(concat!(
            "schema = 1\nid = \"lamp\"\n\n",
            "[[nodes]]\nid = \"sun\"\nkind = \"light.directional\"\n",
        ));
        assert_eq!(glb_url_of(&lamp).as_deref(), Ok(GLB_URL));
    }

    // An external image is a file beside the glb, not beside the page: its URL
    // is the glb's directory plus its own relative `uri`, and a bare glb name
    // leaves the uri as the page-relative path.
    //
    // MUT:external-url-uri-only — returning the uri alone reds every dir case;
    // MUT:external-url-drops-slash — slicing at the last `/` instead of past
    // it reds `glb/albedo.png` (it becomes `glbalbedo.png`).
    #[test]
    fn an_external_images_url_is_the_glbs_directory_plus_its_uri() {
        assert_eq!(external_url_of("cube.glb", "albedo.png"), "albedo.png");
        assert_eq!(
            external_url_of("glb/cube.glb", "albedo.png"),
            "glb/albedo.png"
        );
        assert_eq!(
            external_url_of("glb/cube.glb", "textures/albedo.png"),
            "glb/textures/albedo.png"
        );
        assert_eq!(external_url_of("a/b/c.glb", "x.png"), "a/b/x.png");
        assert_eq!(
            external_url_of("cube.glb", "textures/albedo.png"),
            "textures/albedo.png"
        );
        // A glTF may spell the same file `./albedo.png` or with a doubled
        // slash; the answer is canonical so a page hook keyed on the URL it
        // was told matches whichever spelling the file chose.
        assert_eq!(
            external_url_of("glb/cube.glb", "./albedo.png"),
            "glb/albedo.png"
        );
        assert_eq!(
            external_url_of("glb/cube.glb", "textures//albedo.png"),
            "glb/textures/albedo.png"
        );
        assert_eq!(external_url_of("cube.glb", "./albedo.png"), "albedo.png");
    }

    // The repository's external-image fixture: the scene names the glb, the
    // glb's JSON names a file beside it, and both files are shipped by the same
    // `scenes/` directory the manifest already copies. One claim in three
    // places; a rename in any of them fails here rather than as a 404 at boot.
    //
    // MUT:external-fixture-uri-renamed — changing the glb's `uri` (say to
    // `albedo2.png`) reds the JSON assertion; MUT:external-fixture-asset-moved —
    // changing the scene's asset reds the glb assertion.
    #[test]
    fn the_external_fixture_names_a_glb_and_the_file_beside_it() {
        let text = include_str!("../scenes/cube-texture-external.toml");
        let document = midori_scene::SceneDocument::from_text(text).expect("the fixture parses");
        assert_eq!(
            glb_url_of(&document).as_deref(),
            Ok("texture-external.glb"),
            "the scene names the external-image glb"
        );
        assert_eq!(
            external_url_of("texture-external.glb", "albedo.png"),
            "albedo.png",
            "the image is fetched beside the glb, which sits beside the page"
        );
        let glb = include_bytes!("../scenes/texture-external.glb");
        let json = String::from_utf8_lossy(glb);
        assert!(
            json.contains(r#""images":[{"uri":"albedo.png"}]"#),
            "the glb's images[0] is the uri the scene resolves"
        );
        assert!(
            std::path::Path::new("scenes/albedo.png").is_file(),
            "the image is in scenes/, the directory the packager copies"
        );
    }

    // The two documents this component cannot draw are refused by name rather
    // than fetched partly: a model naming no file would be drawn under the
    // empty name (nothing is uploaded under it, so it vanishes), and two models
    // naming different files would lose the second one to the silent mesh
    // lookup. Native draws both; this component's single mesh is the limit, so
    // it says so on `data-error`.
    //
    // MUT:glb-url-blank-accepted — answering GLB_URL for an empty `asset` reds
    // the first assertion, which is exactly the `""` draw name that vanished;
    // MUT:glb-url-second-model-wins / glb-url-first-model-only — choosing one of
    // two different files instead of refusing reds the last one.
    #[test]
    fn a_document_this_component_cannot_draw_is_refused_by_name() {
        let doc = |text: &str| {
            midori_scene::SceneDocument::from_text(text).expect("the probe document parses")
        };
        let blank = doc(concat!(
            "schema = 1\nid = \"blank\"\n\n",
            "[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"\"\n",
        ));
        let problem = glb_url_of(&blank).unwrap_err();
        assert!(
            problem.contains("m") && problem.contains("names no asset"),
            "the refusal names the node: {problem}"
        );
        // Two models on the SAME file are fine: the one uploaded mesh is the
        // one both draws look up.
        let same = doc(concat!(
            "schema = 1\nid = \"same\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n",
        ));
        assert_eq!(glb_url_of(&same).as_deref(), Ok("cube.glb"));
        // Two different files: refused, with both names in the message.
        let two = doc(concat!(
            "schema = 1\nid = \"two\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"a.glb\"\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"b.glb\"\n",
        ));
        let problem = glb_url_of(&two).unwrap_err();
        assert!(
            problem.contains("a.glb") && problem.contains("b.glb"),
            "the refusal names both files: {problem}"
        );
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
