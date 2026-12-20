//! The one door every dynamically loaded resource comes through.
//!
//! Today that is the scene's TOML text and the glb bytes the document names
//! (`boot`); the external images an `images[].uri` names are the next kind.
//! When another loader arrives it asks [`ResourceContext`], not the network, and
//! the rules below hold for it without another place to change.
//!
//! # Why a context
//!
//! A page that wants to change how its resources arrive — decrypt a file, pick
//! a mirror, answer from the machine's own copy instead of the network — has to
//! be able to do that without a fork of this crate. So every hook is a Rust
//! function the embedder (or, in the browser, the page's declarative hooks)
//! installs on the context, and the context is the only thing that runs them:
//!
//! - `fetch` — how bytes are acquired at all. The seam: this library opens no
//!   socket itself; `boot` plugs `tairitsu_web::fetch_bytes` in, a host test
//!   plugs a table in. It answers through the callback, synchronously or
//!   later; the context never assumes which.
//! - `rewrites` ([`ResourceContext::rewrite`]) — URL rewriting, which is how a
//!   mirror is selected. A rule is a *prefix* replacement: the first rule
//!   whose `from` is a prefix of the URL is the one that runs (installed order
//!   decides), its `to` replaces that prefix and the rest of the URL is kept.
//!   One pass only: the rewritten URL is not rewritten again. No rule matching
//!   leaves the URL as the caller wrote it.
//! - `provided` ([`ResourceContext::provide`]) — a local copy or a preloaded
//!   resource: a hit answers the request and the fetch never runs.
//! - `transform` ([`ResourceContext::set_transform`]) — a post-fetch
//!   transformation (dynamic decryption). It is handed the **final URL** (the
//!   rewritten one) and the fetched bytes, and answers the bytes to deliver.
//! - `cache` — the byte copy of a resource that was fetched and transformed
//!   successfully, keyed by final URL. A hit answers the next request without
//!   a fetch or a transform.
//!
//! # What a request does, in order
//!
//! [`ResourceContext::get`] resolves the URL in one fixed order:
//!
//! 1. rewrite the URL (first matching rule) — `final_url` below is the result;
//! 2. look in `cache` (keyed by final URL) — a hit answers and stops;
//! 3. look in `provided` (keyed by final URL) — a hit answers and stops;
//! 4. call `fetch` with the final URL;
//! 5. on the fetched bytes, run `transform` when one is installed;
//! 6. cache the bytes that step 5 answered (post-transform), keyed by final
//!    URL — a transform that failed caches nothing;
//! 7. hand the bytes to the caller's callback.
//!
//! The cache is checked **before** `provided`, so a copy the page provides
//! after that URL was fetched does not override the cached one: call
//! [`ResourceContext::clear`] first if a new copy must win. `provided` bytes
//! are delivered as they are — they do not pass through `transform`, because
//! the page decrypts before it provides (see the page-side hooks below) — and
//! they are not copied into the cache: they stay the page's copy, re-read on
//! every request. `provide` on an existing URL replaces the bytes; `clear`
//! removes the URL from both `cache` and `provided`.
//!
//! # Text
//!
//! The context deals in bytes: a text resource reaches its caller through
//! [`ResourceContext::get_text`], which decodes with `String::from_utf8` (not
//! a lossy path — a scene with a bad byte is refused by name rather than
//! parsed from U+FFFD). The byte copy is cached before it is decoded, so a
//! decode failure is not a fetch failure: the next `get_text` answers from the
//! cache and fails the same way instead of fetching again. A caller that wants
//! another encoding reads the bytes with [`ResourceContext::get`] and decodes
//! them itself.
//!
//! # Errors
//!
//! - `fetch`'s error is delivered to the callback verbatim (the hook knows
//!   what broke; the caller adds its own context);
//! - a `transform` error arrives as `transform <final URL>: <reason>`, and
//!   nothing is cached;
//! - `get_text`'s decode error names the URL asked for.
//!
//! A `fetch` or `transform` error caches nothing, so a retry reaches the
//! fetch again. A byte copy that was fetched fine and only failed to decode
//! IS cached (the `# Text` section above): the fetch succeeded.
//!
//! # Page-side hooks (declarative)
//!
//! The hooks above are Rust closures, which the browser cannot hand to a
//! component: the WIT boundary passes values, not functions. The page's hooks
//! are therefore declarative, three functions that write into the
//! boot-held context:
//!
//! - `resource-rewrite(from, to)` — [`ResourceContext::rewrite`];
//! - `resource-provide(url, bytes)` — [`ResourceContext::provide`];
//! - `resource-clear(url)` — [`ResourceContext::clear`].
//!
//! **They are not exported in this slice, and this is not an oversight.**
//! midori-web's component exports are the ones tairitsu's `browser-full` world
//! declares (`event-callbacks`, `lifecycle`, ... — a fixed list owned by
//! tairitsu); this crate's only symbol outside it is the
//! `tairitsu_component_bootstrap` C entry that `lifecycle.start` calls, which
//! the page cannot reach. Declaring a `resource-hooks` interface means adding
//! it to tairitsu's world and regenerating its bindings — a cross-repository
//! WIT change that is out of scope here. The three functions above are the
//! surface those exports should call when the interface exists; until then the
//! hooks are installed through this module's Rust API (a host or an embedder),
//! not from the page.
//!
//! A page cannot install a `transform` either, for the same reason. It has two
//! honest routes to the same effect instead of a function:
//!
//! (a) decrypt the bytes itself and hand them to `resource-provide` — the
//!     context then never fetches that URL, and its copy is delivered as-is;
//! (b) a host or embedder that owns its own [`ResourceContext`] (the crate's
//!     public API) installs a `transform` with
//!     [`ResourceContext::set_transform`]. The component's own context lives
//!     inside `boot` and nothing outside reads it yet, so a page cannot reach
//!     route (b) until the resource-hooks interface above exists.
//!
//! No cryptographic format is invented here: `transform` is a hook, and what
//! goes in it is the embedder's choice.
//!
//! # Sharing the hooks with a deferred fetch
//!
//! `fetch` answers later in the browser, after [`ResourceContext::get`] has
//! returned, so the callback it is handed cannot borrow the context. The cache
//! and the transform are therefore shared (`Rc<RefCell<..>>` / `Rc<dyn Fn>`),
//! cloned into that callback; a fetch that settles long after `get` returned
//! still transforms, caches and answers. A context is single-threaded (the
//! component model runs a guest on one thread), which is why `Rc` and not
//! `Arc`.
//!
//! # An example
//!
//! ```
//! use midori_web::resource::ResourceContext;
//!
//! // The seam a host test plugs a table into; the browser plugs fetch_bytes.
//! let fetch = Box::new(|url: &str, on_done: Box<dyn FnOnce(Result<Vec<u8>, String>)>| {
//!     on_done(Ok(format!("fetched {url}").into_bytes()));
//! });
//! let mut context = ResourceContext::new(fetch);
//! // A mirror rule and a copy that came from somewhere else.
//! context.rewrite("cube.glb", "https://mirror.example/cube.glb");
//! context.provide("cube.toml", b"schema = 1".to_vec());
//!
//! let answers = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
//! let settle = |context: &mut ResourceContext, url: &str, answers: &std::rc::Rc<std::cell::RefCell<Vec<Result<String, String>>>>| {
//!     let sink = std::rc::Rc::clone(answers);
//!     context.get(url, Box::new(move |answer| {
//!         sink.borrow_mut().push(answer.map(|bytes| String::from_utf8(bytes).unwrap()));
//!     }));
//! };
//! settle(&mut context, "cube.glb", &answers);
//! settle(&mut context, "cube.toml", &answers);
//!
//! let answers = answers.borrow();
//! assert_eq!(answers[0], Ok("fetched https://mirror.example/cube.glb".to_owned()));
//! assert_eq!(answers[1], Ok("schema = 1".to_owned()));
//! ```

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// How bytes are acquired: the caller names a URL, the hook answers through
/// the callback, now or later. This is the crate's whole network seam — nothing
/// else in `midori-web` opens a socket or asks the host for a fetch.
pub type Fetch = Box<dyn Fn(&str, Box<dyn FnOnce(Result<Vec<u8>, String>)>)>;

/// The post-fetch transformation: `(final URL, fetched bytes) -> bytes to
/// deliver`. See [`ResourceContext::set_transform`].
pub type Transform = Box<dyn Fn(&str, Vec<u8>) -> Result<Vec<u8>, String>>;

/// What a request answers through: the bytes, or the reason they did not
/// arrive. Called exactly once by the context, from the fetch's callback.
pub type OnDone = Box<dyn FnOnce(Result<Vec<u8>, String>)>;

/// The cache, shared with fetch callbacks that settle after `get` returned.
type ByteCache = Rc<RefCell<BTreeMap<String, Vec<u8>>>>;

/// The transform, shared with the same callbacks.
type SharedTransform = Rc<dyn Fn(&str, Vec<u8>) -> Result<Vec<u8>, String>>;

/// The one entry point for a dynamically loaded resource: fetches (through the
/// injected seam), rewrites URLs, answers from a local copy, transforms bytes,
/// and caches what it fetched. The module documentation holds the order and the
/// meaning of every hook; the fields are behind the accessor methods because
/// `cache` and `transform` must be shared with a fetch that answers later.
pub struct ResourceContext {
    /// The byte-acquisition seam; see [`Fetch`].
    fetch: Fetch,
    /// URL rules, first match wins (installed order); see
    /// [`ResourceContext::rewrite`].
    rewrites: Vec<(String, String)>,
    /// Local copies, keyed by final URL; see [`ResourceContext::provide`].
    provided: BTreeMap<String, Vec<u8>>,
    /// The post-fetch transform; see [`ResourceContext::set_transform`].
    transform: Option<SharedTransform>,
    /// Successful fetched-and-transformed bytes, keyed by final URL.
    cache: ByteCache,
}

impl ResourceContext {
    /// A context that acquires bytes through `fetch` and nothing else.
    pub fn new(fetch: Fetch) -> ResourceContext {
        ResourceContext {
            fetch,
            rewrites: Vec::new(),
            provided: BTreeMap::new(),
            transform: None,
            cache: Rc::new(RefCell::new(BTreeMap::new())),
        }
    }

    /// Install a URL rule: a request whose URL starts with `from` is rewritten
    /// to `to` followed by the rest of the URL. The first rule (in the order
    /// installed) whose `from` matches is the one that runs; the answer is not
    /// rewritten again. Rules apply to every request the context serves, and
    /// everything after the rewrite (cache, provided, fetch, transform, cache
    /// key) uses the rewritten URL.
    ///
    /// An EMPTY `from` is a prefix of every URL, so such a rule is a catch-all:
    /// installed first it shadows every rule after it. (The check is the plain
    /// prefix test; an empty prefix is what it matches.)
    // MUT:rewrite-empty-from-rejected — refusing an empty `from` reds the
    // catch-all assertion in `an_empty_rewrite_from_matches_everything`.
    pub fn rewrite(&mut self, from: &str, to: &str) {
        self.rewrites.push((from.to_owned(), to.to_owned()));
    }

    /// Preload a copy of the resource held under `url`: a request whose final
    /// URL is exactly `url` is answered from this copy and never reaches the
    /// fetch (nor the transform). `url` is the final URL — the rewritten one
    /// when a rule matches; a copy keyed by the request URL is not consulted.
    /// Providing the same URL twice keeps the later bytes. The copy is not
    /// cached: the `provided` table is re-read on every request.
    pub fn provide(&mut self, url: &str, bytes: Vec<u8>) {
        self.provided.insert(url.to_owned(), bytes);
    }

    /// Drop `url` from the cache and from the provided copies, so the next
    /// request for it goes to the fetch again (or finds a fresh `provide`).
    /// `url` is the final URL. Answers whether there was anything to remove.
    pub fn clear(&mut self, url: &str) -> bool {
        let cached = self.cache.borrow_mut().remove(url).is_some();
        let provided = self.provided.remove(url).is_some();
        cached || provided
    }

    /// Install the post-fetch transform (dynamic decryption, re-encoding, ...):
    /// it is called with the final URL and the fetched bytes and answers the
    /// bytes the caller receives. Fetched bytes only — a `provided` copy is
    /// delivered as given. Its success is what the cache keeps (the
    /// post-transform bytes); its failure is delivered to the caller and
    /// caches nothing.
    pub fn set_transform(&mut self, transform: Transform) {
        self.transform = Some(Rc::from(transform));
    }

    /// The URL a request for `url` resolves to: the first matching rewrite
    /// rule applied once, or `url` itself. Everything the context keys (cache,
    /// provided copies, the transform's `kind`, the fetch argument) is this
    /// spelling.
    pub fn final_url(&self, url: &str) -> String {
        for (from, to) in &self.rewrites {
            if let Some(rest) = url.strip_prefix(from.as_str()) {
                return format!("{to}{rest}");
            }
        }
        url.to_owned()
    }

    /// The cached bytes under `final_url` (the final URL), if any.
    pub fn cached(&self, final_url: &str) -> Option<Vec<u8>> {
        self.cache.borrow().get(final_url).cloned()
    }

    /// How many URLs the cache holds.
    pub fn cache_len(&self) -> usize {
        self.cache.borrow().len()
    }

    /// Ask for `url`'s bytes. The order is the module's: rewrite, cache,
    /// provided, fetch, transform, cache, then `on_done`.
    pub fn get(&mut self, url: &str, on_done: OnDone) {
        self.get_shared(url, on_done);
    }

    /// [`ResourceContext::get`] through a shared borrow: boot holds the
    /// context as `Rc<RefCell<ResourceContext>>` so the page's hooks can reach
    /// it later, and a request that answers synchronously (a cached or
    /// provided copy) calls its callback, which may ask for the next resource.
    /// A shared borrow allows that; the mutating entry points are the public
    /// ones.
    pub(crate) fn get_shared(&self, url: &str, on_done: OnDone) {
        let final_url = self.final_url(url);
        // A hit is cloned out and the borrow released IN ITS OWN STATEMENT
        // before the callback runs: a callback is allowed to ask the context
        // for the next resource, and a `Ref` held across it panics on the
        // next insert. `if let Some(x) = self.cache.borrow()...` would keep
        // the temporary alive through the whole block (edition 2024's `if let`
        // does not shorten it), so the lookup stands alone.
        let cached = self.cache.borrow().get(&final_url).cloned();
        if let Some(bytes) = cached {
            on_done(Ok(bytes));
            return;
        }
        if let Some(bytes) = self.provided.get(&final_url).cloned() {
            on_done(Ok(bytes));
            return;
        }
        let cache = Rc::clone(&self.cache);
        let transform = self.transform.clone();
        let key = final_url.clone();
        (self.fetch)(
            &final_url,
            Box::new(move |answer| {
                let outcome = match answer {
                    Ok(bytes) => match &transform {
                        Some(transform) => transform(&key, bytes)
                            .map_err(|error| format!("transform {key}: {error}")),
                        None => Ok(bytes),
                    },
                    Err(error) => Err(error),
                };
                match outcome {
                    Ok(bytes) => {
                        cache.borrow_mut().insert(key, bytes.clone());
                        on_done(Ok(bytes));
                    }
                    Err(error) => on_done(Err(error)),
                }
            }),
        );
    }

    /// Ask for `url` as UTF-8 text: [`ResourceContext::get`], then decode with
    /// `String::from_utf8`. A byte sequence that is not UTF-8 is refused
    /// (`Err` names the URL asked for) instead of being decoded with U+FFFD —
    /// and the fetched bytes stay cached, so the refusal repeats without
    /// another fetch rather than turning into a fetch failure.
    pub fn get_text(&mut self, url: &str, on_done: Box<dyn FnOnce(Result<String, String>)>) {
        self.get_text_shared(url, on_done);
    }

    /// [`ResourceContext::get_text`] through a shared borrow; boot's scene
    /// request uses this for the reason [`ResourceContext::get_shared`] says.
    pub(crate) fn get_text_shared(
        &self,
        url: &str,
        on_done: Box<dyn FnOnce(Result<String, String>)>,
    ) {
        let requested = url.to_owned();
        self.get_shared(
            url,
            Box::new(move |answer| {
                on_done(answer.and_then(|bytes| {
                    String::from_utf8(bytes).map_err(|error| {
                        format!("{requested}: the bytes are not UTF-8 text: {error}")
                    })
                }))
            }),
        );
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// What a settled byte request left for the test to read.
    type Answer = Rc<RefCell<Option<Result<Vec<u8>, String>>>>;
    /// The same for a text request.
    type TextAnswer = Rc<RefCell<Option<Result<String, String>>>>;
    /// The callback a fetch that answers later is holding.
    type Pending = Rc<RefCell<Option<Box<dyn FnOnce(Result<Vec<u8>, String>)>>>>;
    /// What a transform was called with: (kind, bytes) per call.
    type TransformCalls = Rc<RefCell<Vec<(String, Vec<u8>)>>>;

    /// A fetch hook backed by a small table: the fake a host test installs
    /// instead of the browser's `fetch_bytes`. Every requested URL is recorded
    /// in the order asked; a URL with no entry answers an error naming it.
    fn fake_fetch(
        answers: Vec<(&'static str, &'static [u8])>,
    ) -> (Fetch, Rc<RefCell<Vec<String>>>) {
        let urls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&urls);
        let fetch: Fetch = Box::new(move |url, on_done| {
            seen.borrow_mut().push(url.to_owned());
            match answers.iter().find(|(candidate, _)| *candidate == url) {
                Some((_, bytes)) => on_done(Ok(bytes.to_vec())),
                None => on_done(Err(format!("no bytes for {url}"))),
            }
        });
        (fetch, urls)
    }

    /// Run `get` and hand back the answer its callback received; the fake
    /// fetches answer synchronously, so the slot is filled before `get`
    /// returns. (The deferred-fetch test reads its own slot.)
    fn get(context: &mut ResourceContext, url: &str) -> Result<Vec<u8>, String> {
        let answer: Answer = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&answer);
        context.get(
            url,
            Box::new(move |result| *slot.borrow_mut() = Some(result)),
        );
        answer
            .borrow_mut()
            .take()
            .expect("the fetch settled synchronously")
    }

    /// Run `get_text`, same shape.
    fn get_text(context: &mut ResourceContext, url: &str) -> Result<String, String> {
        let answer: TextAnswer = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&answer);
        context.get_text(
            url,
            Box::new(move |result| *slot.borrow_mut() = Some(result)),
        );
        answer
            .borrow_mut()
            .take()
            .expect("the fetch settled synchronously")
    }

    // MUT:rewrite-last-wins — walking `self.rewrites` in reverse reds the
    // first assertion (the rule installed last answers instead of the first).
    // MUT:rewrite-miss-rewrites — answering from the last rule when no rule
    // matched reds the untouched-URL assertion.
    // MUT:rewrite-drops-the-rest — replacing the whole URL with `to` (instead
    // of `to` followed by the rest) reds the prefix assertion.
    #[test]
    fn a_rewrite_picks_the_first_matching_rule_and_leaves_a_miss_alone() {
        let (fetch, _urls) = fake_fetch(Vec::new());
        let mut context = ResourceContext::new(fetch);
        context.rewrite("cube.glb", "https://mirror-a.example/cube.glb");
        context.rewrite("cube.glb", "https://mirror-b.example/cube.glb");
        context.rewrite("https://cdn.example/", "https://mirror-c.example/");
        assert_eq!(
            context.final_url("cube.glb"),
            "https://mirror-a.example/cube.glb",
            "the first rule installed wins"
        );
        assert_eq!(
            context.final_url("https://cdn.example/models/cube.glb"),
            "https://mirror-c.example/models/cube.glb",
            "a rule that does not match is skipped, and the rest of the URL is kept"
        );
        assert_eq!(
            context.final_url("untouched.toml"),
            "untouched.toml",
            "a URL no rule matches is left as the caller wrote it"
        );
    }

    // MUT:rewrite-chains — feeding the rewritten URL back through
    // `final_url` until it stops changing reds this (it would answer
    // "third.glb").

    // An empty `from` is a prefix of every URL: the rule is a catch-all and
    // shadows whatever is installed after it. The behaviour is the plain
    // prefix test doing its job; it is pinned so the empty case cannot quietly
    // start meaning something else (and so the doc's sentence is true).
    //
    // MUT:rewrite-empty-from-rejected — refusing an empty `from` reds the
    // catch-all assertion.
    #[test]
    fn an_empty_rewrite_from_matches_everything() {
        let (fetch, urls) = fake_fetch(vec![("https://mirror.example/cube.glb", b"mirrored")]);
        let mut context = ResourceContext::new(fetch);
        context.rewrite("", "https://mirror.example/");
        context.rewrite("cube.glb", "shadowed.glb");
        assert_eq!(
            context.final_url("cube.glb"),
            "https://mirror.example/cube.glb",
            "the empty rule catches the URL first and keeps the rest"
        );
        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(&b"mirrored"[..]),
            "and the request runs against the catch-all's answer"
        );
        assert_eq!(urls.borrow().len(), 1);
    }

    #[test]
    fn a_rewrite_does_not_chain_into_another_rule() {
        let (fetch, _urls) = fake_fetch(Vec::new());
        let mut context = ResourceContext::new(fetch);
        context.rewrite("first.glb", "second.glb");
        context.rewrite("second.glb", "third.glb");
        assert_eq!(
            context.final_url("first.glb"),
            "second.glb",
            "one pass: the first rule's answer is final"
        );
    }

    // The rewritten URL is what the fetch is asked for and what the cache is
    // keyed by; the URL the caller wrote is neither. Without this a mirror
    // rule would fetch from one place and cache under another name, and the
    // second get would fetch the original again.
    //
    // MUT:get-ignores-rewrite — resolving the final URL to `url` reds the
    // first assertion (the fetch asks for the unrewritten name and 404s);
    // MUT:cache-key-is-the-request-url — keying the cache by `url` instead of
    // `final_url` reds the `cached` assertion; MUT:cache-hit-refetches —
    // skipping the cache lookup reds the fetch count (the second get goes back
    // to the mirror).
    #[test]
    fn the_rewritten_url_is_the_key_the_cache_and_the_fetch_use() {
        let (fetch, urls) = fake_fetch(vec![(
            "https://mirror.example/cube.glb",
            b"from the mirror",
        )]);
        let mut context = ResourceContext::new(fetch);
        context.rewrite("cube.glb", "https://mirror.example/cube.glb");

        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"from the mirror".as_slice()),
            "the bytes came through the rewrite"
        );
        assert_eq!(urls.borrow().len(), 1);
        assert_eq!(
            urls.borrow()[0],
            "https://mirror.example/cube.glb",
            "the fetch asked for the rewritten URL"
        );
        assert_eq!(
            context.cached("https://mirror.example/cube.glb").as_deref(),
            Some(b"from the mirror".as_slice()),
            "the cache key is the final URL"
        );
        assert_eq!(
            context.cached("cube.glb"),
            None,
            "the request URL is not a cache key"
        );

        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"from the mirror".as_slice()),
            "the second get answers the same bytes"
        );
        assert_eq!(urls.borrow().len(), 1, "and did not fetch again");
    }

    // A provided copy answers the request before any fetch, and is delivered
    // as given: the transform is a fetch hook, and a page that provides bytes
    // has already decrypted them itself (see the module's page-side routes).
    // The copy is not copied into the fetched cache — it stays the page's
    // copy, re-read on every request.
    //
    // MUT:provided-ignored — dropping the provided branch reds the bytes
    // assertion (the fetch answers "no bytes for ...") and the no-fetch one.
    // MUT:provided-run-through-the-transform — calling `transform` on provided
    // bytes reds the transform-count assertion.
    // MUT:provided-copies-into-the-cache — inserting provided bytes into the
    // cache reds the `cache_len` assertion.
    #[test]
    fn a_provided_resource_skips_the_fetch_and_its_transform() {
        let (fetch, urls) = fake_fetch(Vec::new());
        let mut context = ResourceContext::new(fetch);
        context.rewrite("cube.glb", "https://mirror.example/cube.glb");
        context.provide("https://mirror.example/cube.glb", b"local copy".to_vec());
        let transformed = Rc::new(Cell::new(0));
        let counter = Rc::clone(&transformed);
        context.set_transform(Box::new(move |_kind, bytes| {
            counter.set(counter.get() + 1);
            Ok(bytes)
        }));

        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"local copy".as_slice()),
            "the provided copy answers"
        );
        assert!(
            urls.borrow().is_empty(),
            "a provided resource never reaches the fetch"
        );
        assert_eq!(
            transformed.get(),
            0,
            "provided bytes are delivered as given, not transformed"
        );
        assert_eq!(
            context.cache_len(),
            0,
            "the provided copy is not copied into the fetched cache"
        );
    }

    // The provided table is keyed by the final URL, like the cache: a copy
    // stored under the URL the caller wrote is not consulted once a rule
    // rewrites it.
    //
    // MUT:provided-keyed-by-request-url — looking `provided` up with the URL
    // the caller asked for reds the failure assertion (the local copy answers
    // and no error mentions the mirror).
    #[test]
    fn a_provided_resource_is_keyed_by_the_final_url() {
        let (fetch, _urls) = fake_fetch(Vec::new());
        let mut context = ResourceContext::new(fetch);
        context.rewrite("cube.glb", "https://mirror.example/cube.glb");
        context.provide("cube.glb", b"a copy under the request URL".to_vec());

        let problem = get(&mut context, "cube.glb").unwrap_err();
        assert!(
            problem.contains("https://mirror.example/cube.glb"),
            "the copy under the request URL is not consulted: {problem}"
        );
    }

    // The documented order puts the cache before `provided`: a copy provided
    // after a fetch does not override it; `clear` (which drops both) is how the
    // resource gets back onto the fetch.
    //
    // MUT:provided-before-cache — checking `provided` before the cache reds
    // the first cached-get assertion (the later copy would answer);
    // MUT:clear-leaves-the-provided-copy — removing only the cache in `clear`
    // reds the assertion after the first clear (the provided copy would keep
    // answering instead of the fetch running again);
    // MUT:clear-leaves-the-cache — removing only the provided copy reds the
    // cached-copy assertion after the clear (the stale fetch would answer).
    #[test]
    fn a_provided_copy_does_not_override_a_cached_fetch_and_clear_drops_both() {
        let (fetch, urls) = fake_fetch(vec![("cube.glb", b"fetched")]);
        let mut context = ResourceContext::new(fetch);
        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"fetched".as_slice())
        );
        context.provide("cube.glb", b"provided later".to_vec());
        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"fetched".as_slice()),
            "the cache is checked first: a later provide needs a clear"
        );
        assert_eq!(urls.borrow().len(), 1, "still the single fetched copy");

        assert!(
            context.clear("cube.glb"),
            "clear reports it removed something"
        );
        assert_eq!(context.cached("cube.glb"), None, "the cached copy is gone");
        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"fetched".as_slice()),
            "with the provided copy gone too, the fetch happens again"
        );
        assert_eq!(urls.borrow().len(), 2, "one more fetch, no provided answer");

        assert!(
            context.clear("cube.glb"),
            "the re-fetched copy was there to remove"
        );
        context.provide("cube.glb", b"provided later".to_vec());
        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"provided later".as_slice()),
            "a copy provided under a URL with no cached copy answers"
        );
        assert_eq!(urls.borrow().len(), 2, "and does not fetch");
        assert!(
            context.clear("cube.glb"),
            "the provided copy was there to remove"
        );
        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"fetched".as_slice())
        );
        assert_eq!(
            urls.borrow().len(),
            3,
            "with both copies cleared the fetch happens again"
        );
    }

    // MUT:provide-first-copy-wins — an `entry(...).or_insert(..)` instead of
    // the insert reds the second-copy assertion.
    #[test]
    fn providing_the_same_url_again_replaces_the_copy() {
        let (fetch, urls) = fake_fetch(Vec::new());
        let mut context = ResourceContext::new(fetch);
        context.provide("cube.glb", b"first".to_vec());
        context.provide("cube.glb", b"second".to_vec());
        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(b"second".as_slice()),
            "the later provide wins"
        );
        assert!(urls.borrow().is_empty());
    }

    // The transform runs on fetched bytes only; it is told the final URL
    // (the rewritten one) and its answer is what the caller gets *and* what
    // the cache keeps — so a cached read is the plain bytes and runs neither
    // the fetch nor the transform again.
    //
    // MUT:transform-not-applied — delivering the fetched bytes unchanged reds
    // the plain assertion; MUT:transform-kind-is-the-request-url — passing the
    // URL the caller asked for reds the recorded-URL assertion;
    // MUT:raw-bytes-cached — caching the pre-transform bytes reds the
    // cached/plain assertions on the second read.
    #[test]
    fn a_transform_after_the_fetch_returns_and_caches_the_plain_bytes() {
        let (fetch, urls) = fake_fetch(vec![("https://mirror.example/cube.glb", b"ciphertext")]);
        let mut context = ResourceContext::new(fetch);
        context.rewrite("cube.glb", "https://mirror.example/cube.glb");
        let seen: TransformCalls = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&seen);
        context.set_transform(Box::new(move |kind, bytes| {
            log.borrow_mut().push((kind.to_owned(), bytes.clone()));
            Ok(bytes.iter().map(|&byte| byte ^ 0xff).collect())
        }));

        let expected: Vec<u8> = b"ciphertext".iter().map(|&byte| byte ^ 0xff).collect();
        assert_eq!(
            get(&mut context, "cube.glb").as_deref(),
            Ok(expected.as_slice()),
            "the transform's bytes are what arrives"
        );
        let calls = seen.borrow();
        assert_eq!(calls.len(), 1, "one transform, after one fetch");
        assert_eq!(
            calls[0].0, "https://mirror.example/cube.glb",
            "the transform is told the final URL"
        );
        assert_eq!(calls[0].1, b"ciphertext", "and gets the fetched bytes");
        drop(calls);
        assert_eq!(
            context.cached("https://mirror.example/cube.glb"),
            Some(expected.clone()),
            "the cache holds the transformed bytes"
        );
        assert_eq!(
            get(&mut context, "cube.glb"),
            Ok(expected),
            "a cached read answers the plain bytes"
        );
        assert_eq!(urls.borrow().len(), 1, "one fetch");
        assert_eq!(seen.borrow().len(), 1, "one transform");
    }

    // MUT:transform-failure-swallowed — answering the fetched bytes anyway
    // reds the error assertions; MUT:transform-failure-cached — caching before
    // the transform runs (or on its failure) reds the cache/retry assertions.
    #[test]
    fn a_failing_transform_propagates_and_caches_nothing() {
        let (fetch, urls) = fake_fetch(vec![("cipher.bin", b"ciphertext")]);
        let mut context = ResourceContext::new(fetch);
        context.set_transform(Box::new(|_kind, _bytes| Err("bad ciphertext".to_owned())));

        let problem = get(&mut context, "cipher.bin").unwrap_err();
        assert!(
            problem.contains("bad ciphertext"),
            "the transform's reason survives: {problem}"
        );
        assert!(
            problem.contains("cipher.bin"),
            "and the URL it was transforming: {problem}"
        );
        assert_eq!(context.cache_len(), 0, "a failed transform caches nothing");
        let _ = get(&mut context, "cipher.bin");
        assert_eq!(urls.borrow().len(), 2, "the next get tries again");
    }

    // MUT:fetch-error-swallowed — mapping the fetch's Err to Ok(empty) reds
    // the verbatim-message assertion; MUT:fetch-error-cached — caching on a
    // failure reds the second-call assertion.
    #[test]
    fn a_fetch_failure_is_propagated_untouched_and_not_cached() {
        let (fetch, urls) = fake_fetch(Vec::new());
        let mut context = ResourceContext::new(fetch);

        let error = get(&mut context, "missing.glb").unwrap_err();
        assert_eq!(
            error, "no bytes for missing.glb",
            "the fetch hook's own message arrives verbatim"
        );
        assert_eq!(context.cache_len(), 0);
        let _ = get(&mut context, "missing.glb");
        assert_eq!(urls.borrow().len(), 2, "a failed fetch is not remembered");
    }

    // Text goes through `String::from_utf8`, which refuses bytes that are not
    // UTF-8 by name (the old `fetch_text` path decoded text in the host, where
    // a binary asset became U+FFFD silently). The byte copy is cached before
    // the decode, so the refusal repeats from the cache instead of fetching
    // again — a decode failure is not a fetch failure.
    //
    // MUT:text-decodes-with-replacement — `String::from_utf8_lossy` reds the
    // refusal assertion; MUT:text-error-without-the-url — dropping the
    // requested URL from the message reds the contains assertion.

    // A cache hit answers SYNCHRONOUSLY, and its callback is allowed to ask
    // for the next resource — the documented contract (`Fetch` answers now or
    // later, and a callback may chain). That means the `Ref` into the cache
    // must be gone before the callback runs: `if let Some(bytes) =
    // self.cache.borrow().get(..).cloned()` keeps the temporary alive through
    // the whole block (edition 2024 does not shorten it), so the nested insert
    // panics on an already-borrowed RefCell. This test nests exactly that: a
    // cache hit whose callback fetches (and therefore caches) another URL.
    //
    // MUT:cache-hit-holds-the-borrow — putting the lookup back into the `if
    // let` reds this with `RefCell already borrowed`.
    #[test]
    fn a_cache_hit_callback_can_ask_for_the_next_resource() {
        let (fetch, urls) = fake_fetch(vec![("first.toml", b"one"), ("second.toml", b"two")]);
        let mut context = ResourceContext::new(fetch);
        // Warm the cache, then hit it.
        assert_eq!(get(&mut context, "first.toml").as_deref(), Ok(&b"one"[..]));
        let nested: Answer = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&nested);
        let shared = std::rc::Rc::new(std::cell::RefCell::new(context));
        // The outer request hits the cache (synchronously), and its callback
        // asks for a URL the fetch answers immediately — which writes the
        // cache while the outer borrow would still be alive under the bug.
        let outer = std::rc::Rc::clone(&shared);
        let inner = std::rc::Rc::clone(&shared);
        outer.borrow().get_shared(
            "first.toml",
            Box::new(move |answer| {
                assert_eq!(answer.as_deref(), Ok(&b"one"[..]));
                let slot = std::rc::Rc::clone(&slot);
                inner.borrow().get_shared(
                    "second.toml",
                    Box::new(move |answer| *slot.borrow_mut() = Some(answer)),
                );
            }),
        );
        let answer = nested
            .borrow_mut()
            .take()
            .expect("the nested fetch settled");
        assert_eq!(
            answer.as_deref(),
            Ok(&b"two"[..]),
            "the nested request arrived"
        );
        assert_eq!(
            urls.borrow().len(),
            2,
            "one fetch a URL, the hit did not refetch"
        );
    }

    #[test]
    fn get_text_decodes_utf8_and_refuses_bytes_that_are_not_text() {
        let (fetch, urls) = fake_fetch(vec![
            ("scene.toml", b"schema = 1\n"),
            ("raw.bin", &[0xff, 0xfe, 0x00]),
        ]);
        let mut context = ResourceContext::new(fetch);

        assert_eq!(
            get_text(&mut context, "scene.toml").as_deref(),
            Ok("schema = 1\n"),
            "valid UTF-8 arrives as text"
        );
        let problem = get_text(&mut context, "raw.bin").unwrap_err();
        assert!(
            problem.contains("raw.bin"),
            "the refusal names the URL asked for: {problem}"
        );
        assert!(
            problem.contains("UTF-8"),
            "and says what was refused: {problem}"
        );
        assert_eq!(
            context.cached("raw.bin"),
            Some(vec![0xff, 0xfe, 0x00]),
            "the fetched bytes stay cached even when they do not decode"
        );
        assert_eq!(
            get_text(&mut context, "raw.bin").unwrap_err(),
            problem,
            "a second read answers from the cache and fails the same way"
        );
        assert_eq!(
            urls.borrow().len(),
            2,
            "one fetch per URL, no refetch for a decode failure"
        );
    }

    // The browser's fetch answers later, after `get` has returned: the
    // callback the context hands it carries its own handle on the cache and
    // the transform, not a borrow of the context. Host tests can still drive
    // that path: keep the callback, settle it afterwards.
    //
    // MUT:deferred-cache-not-shared — giving the callback a fresh map instead
    // of `Rc::clone(&self.cache)` reds the final `cached` assertion.
    #[test]
    fn a_deferred_fetch_settles_after_get_has_returned() {
        let pending: Pending = Rc::new(RefCell::new(None));
        let stash = Rc::clone(&pending);
        let mut context = ResourceContext::new(Box::new(move |_url, on_done| {
            *stash.borrow_mut() = Some(on_done);
        }));
        let transformed = Rc::new(Cell::new(0));
        let counter = Rc::clone(&transformed);
        context.set_transform(Box::new(move |_kind, bytes| {
            counter.set(counter.get() + 1);
            Ok(bytes)
        }));
        let answer: Answer = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&answer);
        context.get(
            "later.glb",
            Box::new(move |result| *slot.borrow_mut() = Some(result)),
        );

        assert!(answer.borrow().is_none(), "the fetch has not answered yet");
        assert_eq!(
            context.cache_len(),
            0,
            "and nothing is cached before the bytes arrive"
        );

        let settle = pending
            .borrow_mut()
            .take()
            .expect("the fetch kept the callback");
        settle(Ok(b"bytes".to_vec()));

        assert_eq!(
            answer.borrow_mut().take(),
            Some(Ok(b"bytes".to_vec())),
            "the deferred answer arrives"
        );
        assert_eq!(transformed.get(), 1, "and was transformed after the fetch");
        assert_eq!(
            context.cached("later.glb"),
            Some(b"bytes".to_vec()),
            "and cached"
        );
    }
}
