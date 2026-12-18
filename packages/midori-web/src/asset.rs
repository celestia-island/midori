//! Where the component's assets come from, kept where the host can test it.
//!
//! `boot.rs` compiles only for `wasm32-wasip2`, so a test there never runs on
//! the host. The two facts that decide whether the fetch works at all — the URL
//! the component asks for, and the packager being told to put that file beside
//! the page — live here, where `cargo test` can see them.

/// The scene, beside the page. The packager copies `scenes/cube.toml` into the
/// dist under this name (see `SCENES_ARE_PUBLIC`); `fetch_text` asks for it
/// relative to the page. A page that wants another scene gets one when tairitsu
/// exposes the window's search string (only `get_pathname` is there today).
pub const SCENE_URL: &str = "cube.toml";

/// The `[package.metadata.tairitsu.assets]` table that ships the scene. Read
/// from this crate's own manifest at compile time, so the test below pins what
/// the packager will read rather than a copy of it.
#[cfg(test)]
const MANIFEST: &str = include_str!("../Cargo.toml");

#[cfg(test)]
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
    fn the_manifest_tells_the_packager_to_ship_the_scenes() {
        assert!(
            MANIFEST.contains("extra-public-dirs = [\"scenes\"]"),
            "without it the packager leaves cube.toml out of the dist and the fetch 404s"
        );
    }
}
