//! The load chain: the scene, the glb it names, then every external image the
//! glb names — all through one `resource::ResourceContext`.
//!
//! `boot` owns the canvas and the GPU upload; the artifacts those need are
//! assembled here, where a host test can drive the whole chain with a fake
//! fetch (`ResourceContext::new`) instead of the browser's `fetch_bytes`.
//! That is what proves the page's hooks apply to an external image too: the
//! same context rewrites, provides and caches the scene, the glb and the
//! `images[].uri` files, in the order below.
//!
//! # The order, and why the image fetches are sequential
//!
//! 1. the scene's text (`asset::SCENE_URL`), decoded as UTF-8 by
//!    `ResourceContext::get_text` — a bad byte is refused, not replaced;
//! 2. the document's `model.gltf` asset (`asset::glb_url_of`), as bytes —
//!    a text fetch would decode the binary into U+FFFD;
//! 3. `gltf::read_glb` on those bytes: the model, and the external images' list
//!    (each one's material slot, relative `uri`, sampler and declared mimeType);
//!    a `data:` URI image is decoded here instead, so it never joins the list;
//! 4. each external image in `Model::external_images` order, resolved against
//!    the glb's own directory (`asset::external_url_of`), one request at a
//!    time;
//! 5. `gltf::install_external_images` once every file has arrived, then the
//!    caller draws.
//!
//! Step 4 is sequential (the callback for image `i` asks for image `i + 1`)
//! rather than concurrent. The context answers synchronously for a provided or
//! cached copy, and the next request may then run from inside the previous
//! callback, so the sequential chain is the one shape that needs no re-entrancy
//! bookkeeping. The error names the FIRST missing image in the file's order,
//! and the request order is deterministic, which is what a test can pin. The
//! cost is one round trip per image for a fetch that answers asynchronously
//! (the browser): a glb with N external images takes N requests after the glb,
//! and no frame is drawn until all of them arrive anyway.
//!
//! # What is not here
//!
//! A missing image
//! publishes its URL on `data-error` and leaves the canvas blank rather than
//! drawing the model with a fallback where the file said an image. (Each
//! external image is decoded into its slot as it arrives; nothing is UPLOADED
//! or drawn until all of them are in, and a failure publishes and returns.) A
//! `data:` URI image is already decoded by the time step 4 runs, so the chain
//! requests nothing for it; every other scheme is refused at parse time (step
//! 3) by name (`gltf`'s docs hold the rules); a cross-origin fetch is the page's and the
//! host's business — this chain asks the context for a relative path, and
//! whatever `fetch` answers is the host's answer.
#![forbid(unsafe_code)]

use crate::gltf::{self, Model};
use crate::resource::ResourceContext;
use std::cell::RefCell;
use std::rc::Rc;

/// The external images a finished sequence of requests answers with, in
/// request order.
type Images = Vec<Vec<u8>>;
/// The callback a finished image sequence answers through.
type ImagesDone = Box<dyn FnOnce(Result<Images, String>)>;

/// What the chain assembled for the GPU: the parsed document, the name the
/// uploaded mesh answers to, and the model with every external image decoded
/// into its slot.
#[allow(missing_docs)] // a field is its own name
pub struct Loaded {
    pub document: midori_scene::SceneDocument,
    /// The `model.gltf` `asset`: the name the glb was fetched under and the
    /// name `scene::frame`'s draw is matched by.
    pub asset: String,
    pub model: Model,
}

/// Run the chain over `resources` and hand the outcome to `done`.
///
/// Every request goes through the one context
/// (`ResourceContext::get_text_shared` / `get_shared`), so a page hook
/// installed before the boot rewrites, provides or clears any of the three
/// kinds of URL — an external image included — exactly as it does the scene.
/// `done` runs exactly once: `Ok` when the scene, the glb and every external
/// image arrived and decoded; `Err` is the message `data-error` publishes,
/// naming the URL that failed and why.
pub fn load(
    resources: &Rc<RefCell<ResourceContext>>,
    scene_url: &str,
    done: Box<dyn FnOnce(Result<Loaded, String>)>,
) {
    // A shared borrow of the context is held while the request is made, and a
    // request that answers synchronously (a cached or provided copy) runs its
    // callback — which asks for the next resource — inside that borrow. A
    // second shared borrow allows that; every request below uses its own `Rc`
    // so moving one into a callback does not disturb the one being borrowed.
    let request = Rc::clone(resources);
    let context = Rc::clone(resources);
    // The callback is boxed with a 'static bound: the URL it names in an error
    // has to be owned, not the caller's borrow.
    let requested = scene_url.to_owned();
    request.borrow().get_text_shared(
        scene_url,
        Box::new(move |answer| {
            let text = match answer {
                Ok(text) => text,
                Err(error) => {
                    // `get_text` names the URL when the bytes arrived but were
                    // not UTF-8; a fetch's own error names only its reason, so
                    // the request URL belongs on that one.
                    let problem = if error.starts_with(&requested) {
                        error
                    } else {
                        format!("fetch {requested}: {error}")
                    };
                    done(Err(problem));
                    return;
                }
            };
            let document = match midori_scene::SceneDocument::from_text(&text) {
                Ok(document) => document,
                Err(error) => {
                    done(Err(format!("scene: {error}")));
                    return;
                }
            };
            let asset = match crate::asset::glb_url_of(&document) {
                Ok(asset) => asset,
                Err(error) => {
                    done(Err(error));
                    return;
                }
            };
            let glb_url = asset.clone();
            // The error below names the glb; the request borrows the name.
            let glb_label = glb_url.clone();
            let glb_request = Rc::clone(&context);
            let glb_context = Rc::clone(&context);
            glb_request.borrow().get_shared(
                &glb_url,
                Box::new(move |answer| {
                    let bytes = match answer {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            done(Err(format!("fetch {glb_label}: {error}")));
                            return;
                        }
                    };
                    let model = match gltf::read_glb(&bytes) {
                        Ok(model) => model,
                        Err(error) => {
                            done(Err(format!("{asset}: {error}")));
                            return;
                        }
                    };
                    let urls: Vec<String> = model
                        .external_images
                        .iter()
                        .map(|image| crate::asset::external_url_of(&asset, &image.uri))
                        .collect();
                    let install_asset = asset.clone();
                    fetch_images(
                        glb_context,
                        Rc::new(urls),
                        Rc::new(RefCell::new(Vec::new())),
                        Box::new(move |answer| {
                            let fetched = match answer {
                                Ok(fetched) => fetched,
                                Err(error) => {
                                    done(Err(error));
                                    return;
                                }
                            };
                            let mut model = model;
                            match gltf::install_external_images(&mut model, &fetched) {
                                Ok(()) => done(Ok(Loaded {
                                    document,
                                    asset: install_asset,
                                    model,
                                })),
                                Err(error) => {
                                    done(Err(format!("{install_asset}: {error}")));
                                }
                            }
                        }),
                    );
                }),
            );
        }),
    );
}

/// Fetch `urls` one after another, pushing each answer into `fetched`, then hand
/// the answers to `done` in the same order. The URL that fails is named in the
/// error; nothing after it is requested.
fn fetch_images(
    resources: Rc<RefCell<ResourceContext>>,
    urls: Rc<Vec<String>>,
    fetched: Rc<RefCell<Images>>,
    done: ImagesDone,
) {
    let at = fetched.borrow().len();
    let Some(url) = urls.get(at).cloned() else {
        let answers = std::mem::take(&mut *fetched.borrow_mut());
        done(Ok(answers));
        return;
    };
    // The callback names the URL in its error; the request borrows it.
    let label = url.clone();
    let request = Rc::clone(&resources);
    let next_urls = Rc::clone(&urls);
    let next_fetched = Rc::clone(&fetched);
    request.borrow().get_shared(
        &url,
        Box::new(move |answer| match answer {
            Ok(bytes) => {
                next_fetched.borrow_mut().push(bytes);
                fetch_images(resources, next_urls, next_fetched, done);
            }
            Err(error) => done(Err(format!("fetch {label}: {error}"))),
        }),
    );
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::resource::Fetch;

    /// The repository's external-image fixture: the scene, the glb whose
    /// `images[0].uri` names the file, and that file.
    const SCENE: &str = include_str!("../scenes/cube-texture-external.toml");
    const GLB: &[u8] = include_bytes!("../scenes/texture-external.glb");
    const IMAGE: &[u8] = include_bytes!("../scenes/albedo.png");
    /// The URL the chain asks for the fixture's scene. A page's scene URL is
    /// whatever the packager copied; this test only needs the table to match.
    const SCENE_URL: &str = "cube-texture-external.toml";

    /// A fetch backed by a table: the fake a host test installs instead of the
    /// browser's `fetch_bytes`. Every requested URL is recorded in the order
    /// asked; a URL with no entry answers an error naming it.
    fn table(answers: Vec<(&'static str, Vec<u8>)>) -> (Fetch, Rc<RefCell<Vec<String>>>) {
        let urls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&urls);
        let fetch: Fetch = Box::new(move |url, on_done| {
            seen.borrow_mut().push(url.to_owned());
            match answers.iter().find(|(candidate, _)| *candidate == url) {
                Some((_, bytes)) => on_done(Ok(bytes.clone())),
                None => on_done(Err(format!("no bytes for {url}"))),
            }
        });
        (fetch, urls)
    }

    /// Run the chain to completion; the fake fetch answers synchronously, so
    /// the callback has run before `load` returns.
    fn run(resources: &Rc<RefCell<ResourceContext>>, scene_url: &str) -> Result<Loaded, String> {
        let answer: Rc<RefCell<Option<Result<Loaded, String>>>> = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&answer);
        load(
            resources,
            scene_url,
            Box::new(move |outcome| *slot.borrow_mut() = Some(outcome)),
        );
        answer.borrow_mut().take().expect("the chain answered once")
    }

    /// A scene naming a glb in a SUBDIRECTORY, so the image's URL has to be
    /// resolved against the glb's own directory rather than the page's.
    const SUB_SCENE: &str = concat!(
        "schema = 1\nid = \"sub\"\n\n",
        "[[nodes]]\nid = \"quad\"\nkind = \"model.gltf\"\n[nodes.config]\n",
        "asset = \"scene/texture-external.glb\"\n",
    );

    // What the chain is for: three fetches, in order — the scene, the glb the
    // scene names, then the one file the glb's images[0] names — and the model
    // handed back with the image decoded into its base-colour slot.
    //
    // MUT:load-images-not-fetched — skipping the image requests and installing
    // an empty list reds this (the install refuses the count) and the fetch
    // order; MUT:load-install-skipped — handing the model back without the
    // decode leaves the texture empty and reds the pixel assertions.
    #[test]
    fn the_chain_fetches_the_scene_the_glb_then_each_external_image() {
        let (fetch, seen) = table(vec![
            (SCENE_URL, SCENE.as_bytes().to_vec()),
            ("texture-external.glb", GLB.to_vec()),
            ("albedo.png", IMAGE.to_vec()),
        ]);
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        let loaded = run(&resources, SCENE_URL).expect("all three files arrive");
        assert_eq!(
            *seen.borrow(),
            [
                "cube-texture-external.toml",
                "texture-external.glb",
                "albedo.png"
            ],
            "the scene, then the glb, then the image"
        );
        assert_eq!(loaded.asset, "texture-external.glb");
        assert_eq!(loaded.model.external_images.len(), 1);
        let texture = loaded
            .model
            .texture
            .expect("the external image is installed");
        assert_eq!((texture.width, texture.height), (8, 8));
        assert_eq!(&texture.pixels[..4], &[255, 0, 0, 255], "the checker's red");
    }

    // The image's URL is the glb's directory plus its uri: a glb fetched from
    // `scene/` asks for `scene/albedo.png`, not `albedo.png`.
    //
    // MUT:load-uri-resolved-against-the-page — asking for `image.uri` instead
    // of `asset::external_url_of(glb_url, uri)` reds the fetch order and
    // fails this (the table has no `albedo.png` answer).
    #[test]
    fn an_external_image_is_resolved_against_the_glbs_own_directory() {
        let (fetch, seen) = table(vec![
            ("probe.toml", SUB_SCENE.as_bytes().to_vec()),
            ("scene/texture-external.glb", GLB.to_vec()),
            ("scene/albedo.png", IMAGE.to_vec()),
        ]);
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        run(&resources, "probe.toml").expect("the image is beside the glb");
        assert_eq!(
            *seen.borrow(),
            [
                "probe.toml",
                "scene/texture-external.glb",
                "scene/albedo.png"
            ],
            "the glb's directory is where the image lives"
        );
    }

    // A provided copy answers an external image: the page handed the bytes to
    // the shared context, and the chain never reaches the network for it. This
    // is the same hook the scene and the glb already use, now proved on the
    // third kind of URL.
    //
    // MUT:load-provided-copy-missed — asking the fetch instead of the context's
    // provide path (or clearing the copy first) reds the fetch order and the
    // answer (the table has no `albedo.png` entry).
    #[test]
    fn a_provided_copy_answers_an_external_image() {
        let (fetch, seen) = table(vec![
            (SCENE_URL, SCENE.as_bytes().to_vec()),
            ("texture-external.glb", GLB.to_vec()),
        ]);
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        resources.borrow_mut().provide("albedo.png", IMAGE.to_vec());
        let loaded = run(&resources, SCENE_URL).expect("the provided copy answers");
        assert_eq!(
            *seen.borrow(),
            ["cube-texture-external.toml", "texture-external.glb"],
            "the image never reached the fetch"
        );
        assert_eq!(
            loaded
                .model
                .texture
                .expect("the provided image is installed")
                .pixels
                .len(),
            8 * 8 * 4
        );
    }

    // A rewrite rule sends an external image to a mirror: the rule is matched
    // against the resolved URL, so it sees `albedo.png` exactly as the scene and
    // the glb rules see their own names, and the mirror's bytes are what gets
    // decoded and installed.
    //
    // MUT:load-rewrite-bypassed — fetching the request URL directly (the
    // context's rewrite skipped) 404s against the table and reds the fetch
    // order and the answer.
    #[test]
    fn a_rewrite_sends_an_external_image_to_the_mirror() {
        const MIRROR: &str = "https://mirror.example/albedo.png";
        let (fetch, seen) = table(vec![
            (SCENE_URL, SCENE.as_bytes().to_vec()),
            ("texture-external.glb", GLB.to_vec()),
            (MIRROR, IMAGE.to_vec()),
        ]);
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        resources.borrow_mut().rewrite("albedo.png", MIRROR);
        let loaded = run(&resources, SCENE_URL).expect("the mirror answers");
        assert_eq!(
            *seen.borrow(),
            ["cube-texture-external.toml", "texture-external.glb", MIRROR],
            "the image was asked for under the mirror's name"
        );
        assert_eq!(
            &loaded.model.texture.expect("the mirror's image").pixels[..4],
            &[255, 0, 0, 255]
        );
    }

    // A file that does not arrive stops the chain and names itself: the URL is
    // what `data-error` publishes, so the page and a devtools read which file
    // is missing instead of a blank canvas.
    //
    // MUT:load-error-url-dropped — answering the fetch's reason alone reds the
    // exact message.
    #[test]
    fn a_missing_external_image_is_refused_by_its_url() {
        let (fetch, seen) = table(vec![
            (SCENE_URL, SCENE.as_bytes().to_vec()),
            ("texture-external.glb", GLB.to_vec()),
        ]);
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        let error = run(&resources, SCENE_URL)
            .err()
            .expect("the chain refuses the missing image");
        assert_eq!(error, "fetch albedo.png: no bytes for albedo.png");
        assert_eq!(
            *seen.borrow(),
            [
                "cube-texture-external.toml",
                "texture-external.glb",
                "albedo.png"
            ],
            "the request was made, and its failure named"
        );
    }

    // The two earlier requests fail the same way the image does: the scene URL
    // is named when its fetch fails, the glb's when its own does, and a scene
    // that is not a document is named as a scene rather than as a fetch.
    //
    // MUT:load-scene-error-unprefixed — handing the fetch's reason back
    // unprefixed reds the first message; MUT:load-glb-error-unprefixed — the
    // same for the glb reds the second.
    #[test]
    fn a_failing_scene_or_glb_is_named_by_its_url() {
        let (fetch, _seen) = table(Vec::new());
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        let error = run(&resources, SCENE_URL)
            .err()
            .expect("the scene request fails");
        assert_eq!(
            error,
            "fetch cube-texture-external.toml: no bytes for cube-texture-external.toml"
        );
        let (fetch, _seen) = table(vec![(SCENE_URL, SCENE.as_bytes().to_vec())]);
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        let error = run(&resources, SCENE_URL)
            .err()
            .expect("the glb request fails");
        assert_eq!(
            error,
            "fetch texture-external.glb: no bytes for texture-external.glb"
        );
        let (fetch, _seen) = table(vec![(SCENE_URL, b"not a scene".to_vec())]);
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        let error = run(&resources, SCENE_URL)
            .err()
            .expect("the text is not a document");
        assert!(
            error.starts_with("scene: "),
            "the document's refusal is named as a scene: {error}"
        );
    }

    /// The data-URI fixture: the same scene shape, whose glb carries its image
    /// in the JSON as a `data:` URI instead of a file beside it.
    const DATA_SCENE: &str = include_str!("../scenes/cube-texture-data-uri.toml");
    const DATA_GLB: &[u8] = include_bytes!("../scenes/texture-data-uri.glb");

    // A data URI costs no request: the reader decodes the payload while it
    // parses the glb, so the chain asks for the scene and the glb and stops.
    // The fetch table has no data-URI entry to answer and the model is complete.
    //
    // MUT:load-data-uri-fetched — recording a data URI as an external image (so
    // the chain requests its text as a URL) reds the fetch order and the model;
    // MUT:load-data-uri-slot-empty — dropping the parsed slot reds the texture
    // assertion.
    #[test]
    fn a_data_uri_image_costs_no_request() {
        let (fetch, seen) = table(vec![
            ("cube-texture-data-uri.toml", DATA_SCENE.as_bytes().to_vec()),
            ("texture-data-uri.glb", DATA_GLB.to_vec()),
        ]);
        let resources = Rc::new(RefCell::new(ResourceContext::new(fetch)));
        let loaded = run(&resources, "cube-texture-data-uri.toml")
            .expect("the scene and the glb are all it needs");
        assert_eq!(
            *seen.borrow(),
            ["cube-texture-data-uri.toml", "texture-data-uri.glb"],
            "the data URI is decoded while the glb is read, so it is never asked for"
        );
        assert!(loaded.model.external_images.is_empty());
        let texture = loaded.model.texture.expect("the data URI's image");
        assert_eq!((texture.width, texture.height), (8, 8));
        assert_eq!(&texture.pixels[..4], &[255, 0, 0, 255]);
    }
}
