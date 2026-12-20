//! The one door every dynamically loaded resource comes through.
//!
//! Today that is three kinds: the scene's TOML text, the glb bytes the document
//! names, and the external images an `images[].uri` names (`boot`'s `load`
//! chain). An external image is not a special case: it is requested by the
//! relative URL resolved against the glb's directory
//! (`asset::external_url_of`), so a mirror rule, a provided copy, a transform
//! and the cache apply to it exactly as they do to the scene and the glb. When
//! another loader arrives it asks [`ResourceContext`], not the network, and the
//! rules below hold for it without another place to change.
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
//! are therefore declarative, three functions that write into the shared
//! context:
//!
//! - `resource-rewrite(from, to)` — [`ResourceContext::rewrite`], through
//!   [`install_rewrite`];
//! - `resource-provide(url, bytes)` — [`ResourceContext::provide`], through
//!   [`install_provide`];
//! - `resource-clear(url)` — [`ResourceContext::clear`], through
//!   [`install_clear`].
//!
//! ## One context, made on first use
//!
//! The context is a thread-local shared by the boot and the hooks ([`shared`]).
//! It is created on FIRST USE, by whichever entry point runs first: a page may
//! install a hook BEFORE `lifecycle.start` — before `tairitsu_component_bootstrap`
//! calls `boot::run` — and that call creates the context; `run` then takes the
//! same one. [`shared`] never replaces a context that already exists, so a rule
//! or a copy installed first is still there when the first request is made, and
//! the fetch seam handed to the creating call is the one the context keeps for
//! its lifetime. Every entry point on the component passes the same seam
//! (`tairitsu_web::fetch_bytes`), so which one created the context does not
//! change where bytes come from.
//!
//! ## Where the export is
//!
//! tairitsu's `browser-full` world declares the `resource-hooks` export
//! interface (tairitsu #272), and a component built from this crate exports it.
//! The world's `export!` and the interface's `Guest` impl belong to
//! `tairitsu-web`'s `BrowserComponent`; left alone that impl is a NO-OP, and a
//! consumer cannot override it (the type and the trait are both foreign, so the
//! orphan rule refuses the impl, and defining a function with the same export
//! name fails the wasm link outright: `rust-lld: error: duplicate symbol:
//! tairitsu-browser:full/resource-hooks@0.2.0#resource-clear`).
//!
//! tairitsu #273 adds the opt-in feature `consumer-resource-hooks`, which turns
//! the NO-OP into a forwarding seam: the world's `Guest` calls three C symbols
//! that a consuming component defines beside its `tairitsu_component_bootstrap`
//! — `tairitsu_component_resource_rewrite`, `..._provide`, `..._clear` — with
//! the payload's canonical ABI already lowered to `(ptr, len)` pairs. This
//! crate enables that feature and defines the three symbols in `boot`; each
//! hands its payload slices to [`wire_rewrite`] / [`wire_provide`] /
//! [`wire_clear`], which install on the shared context through
//! [`install_rewrite`] / [`install_provide`] / [`install_clear`]. The mapping
//! is one to one: `resource-rewrite(from, to)` → `..._rewrite`,
//! `resource-provide(url, bytes)` → `..._provide`, `resource-clear(url) ->
//! bool` → `..._clear -> i32` (`0` = false, non-zero = true).
//!
//! A payload that is not UTF-8 is dropped silently — the whole call, not half
//! a rule; `clear` answers `0` — because an `extern "C"` symbol must not panic
//! across the component boundary. The consumer contract and the ABI table live
//! in tairitsu's `packages/web/README.md`.
//!
//! ## Ordering: the first fetch happens inside `lifecycle.start`
//!
//! The page-lane boot calls `lifecycle.start` immediately after
//! `__setWasmExports`, and THIS component fetches the scene (then the glb the
//! scene names, then its external images) inside that call. A hook installed
//! from the page after the boot starts therefore arrives AFTER the scene
//! request. A page that wants hooks in
//! place for the first fetch must drive the component from the library lane:
//! `loadComponent → component.resourceHooks.resourceRewrite/resourceProvide/
//! resourceClear → call("start")` (the tairitsu host client's library lane; the
//! page lane's `boot.js` runs `start` for you). There is no in-component
//! lever for it — `start` is the entry point and its fetch is the first thing
//! the component does; a later request sees whatever was installed in between.
//! The hook calls work BEFORE `start` because they are plain exports on the
//! instance and the context is made on first use: the install call creates it,
//! `start` adopts it with the rule or copy in place (see "One context, made on
//! first use" above), and it is the same context either way because every entry
//! passes the same fetch seam.
//!
//! ## Transform
//!
//! A page cannot install a `transform`: the WIT boundary passes values, not
//! functions, and the `resource-hooks` interface has no transform function. It
//! has two honest routes to the same effect instead:
//!
//! (a) decrypt the bytes itself and hand them to `resource-provide` — the
//!     context then never fetches that URL, and its copy is delivered as-is;
//! (b) a host or embedder that owns its own [`ResourceContext`] (the crate's
//!     public API) installs a `transform` with
//!     [`ResourceContext::set_transform`].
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
//! # One thread
//!
//! The context and the handle [`shared`] returns are a single-threaded
//! contract: the component model runs a guest on one thread, and the host test
//! seam is held to the same shape. Three facts make up the contract:
//!
//! - The shared slot is a `thread_local!`, not a process-wide singleton. Two
//!   threads whose first call to [`shared`] is concurrent therefore do not race
//!   and cannot overwrite each other: each thread builds a context of its own
//!   (its initializer runs once, on that thread), and a rule or a copy
//!   installed on one thread is not in force on another. The host test
//!   `the_shared_context_is_one_per_thread_never_process_wide` pins that.
//! - Filling the slot is a check-then-set, and it is not atomic against a
//!   re-entrant initializer: a `fetch()` that calls [`shared`] again creates
//!   and stores an inner context, and the outer call then replaces it with its
//!   own, so two contexts exist and the stored one is the outer's. The
//!   initializers in this crate hand over a seam and nothing else, so the rule
//!   is for embedders (`fetch` must not call back into [`shared`]), not a
//!   case this crate reaches; [`shared`]'s own documentation states it beside
//!   the signature.
//! - The handle is `Rc<RefCell<ResourceContext>>`: `Rc` is neither `Send` nor
//!   `Sync`, and this module forbids unsafe code, so a handle cannot cross a
//!   thread — a `thread::spawn` closure that captures one is a compile error
//!   (E0277), pinned by the `compile_fail` doctest on [`shared`].
//!
//! A host that embeds this crate on several threads and wants one context (one
//! rule set, one cache) must serialize its work on one thread and reach the
//! context there; it cannot share the handle, because that does not compile. A
//! host that calls [`shared`] from whichever thread serves a request gets a
//! context per thread instead — separate caches and separate rule sets, not
//! one context fighting itself.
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

// The one context the boot and the page's hooks share, made on first use (see
// [`shared`]): a page may call a hook before `lifecycle.start` has run, or the
// boot may fetch first; whichever runs first builds the context with the fetch
// seam it hands over, and every later call gets that same context back — the
// slot is filled once and never replaced, so a rule or a copy installed before
// the boot is still there when the boot makes its first request. The module's
// page-side section holds the order and the bootstrap story.
thread_local! {
    static SHARED: RefCell<Option<Rc<RefCell<ResourceContext>>>> = const { RefCell::new(None) };
}

/// The shared context, created with `fetch` if this is the first call.
///
/// `fetch` is consulted only when the context does not exist yet — a call that
/// finds the context already made does not run it (and a `fetch` that
/// re-entered `shared` would store a second context over the first, so the
/// initializers in this crate must not do that). The seam handed to the
/// creating call is the one the context keeps for its lifetime — `boot` passes
/// `tairitsu_web::fetch_bytes`; page hooks install on the context this
/// function already made.
///
/// The slot is thread-local, and the handle this returns is single-threaded:
/// the module's "One thread" section states the contract. In short, another
/// thread calling `shared` builds a context of its own rather than receiving
/// this one, and a handle cannot be sent across threads — `Rc` is not `Send`,
/// so the following does not compile (E0277):
///
/// ```compile_fail
/// let fetch = Box::new(|_url: &str, on_done: Box<dyn FnOnce(Result<Vec<u8>, String>)>| {
///     on_done(Ok(Vec::new()));
/// });
/// let context = midori_web::resource::shared(|| fetch);
/// std::thread::spawn(move || drop(context));
/// ```
pub fn shared(fetch: impl FnOnce() -> Fetch) -> Rc<RefCell<ResourceContext>> {
    // The lookup is its own statement: an `if let` scrutinee keeps its
    // temporaries alive through the block (edition 2024 does not shorten it),
    // and the creation below borrows the slot mutably.
    let existing = SHARED.with(|slot| slot.borrow().clone());
    if let Some(context) = existing {
        return context;
    }
    let context = Rc::new(RefCell::new(ResourceContext::new(fetch())));
    SHARED.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&context)));
    context
}

/// The `resource-rewrite` hook: install a URL rule on the shared context,
/// creating it first if the page got here before the boot did.
///
/// Rule semantics and install order are [`ResourceContext::rewrite`]'s; `fetch`
/// is only consulted when the context does not exist yet (see [`shared`]).
pub fn install_rewrite(fetch: impl FnOnce() -> Fetch, from: &str, to: &str) {
    shared(fetch).borrow_mut().rewrite(from, to);
}

/// The `resource-provide` hook: hand a local copy to the shared context,
/// creating it first if the page got here before the boot did.
///
/// Keying, replacing an earlier copy and delivery semantics are
/// [`ResourceContext::provide`]'s; `fetch` is only consulted when the context
/// does not exist yet (see [`shared`]).
pub fn install_provide(fetch: impl FnOnce() -> Fetch, url: &str, bytes: Vec<u8>) {
    shared(fetch).borrow_mut().provide(url, bytes);
}

/// The `resource-clear` hook: drop `url` from the shared context's cache and
/// provided copies, creating the context first if it does not exist yet.
///
/// Answers whether anything was removed, as [`ResourceContext::clear`] does;
/// `fetch` is only consulted when the context does not exist yet (see
/// [`shared`]).
pub fn install_clear(fetch: impl FnOnce() -> Fetch, url: &str) -> bool {
    shared(fetch).borrow_mut().clear(url)
}

/// The pure half of the consumer symbol
/// `tairitsu_component_resource_rewrite` (the `resource-rewrite` WIT export,
/// through tairitsu-web's `consumer-resource-hooks` arm): validate both
/// payloads as UTF-8 and install one rule through [`install_rewrite`].
///
/// The `(ptr, len)` to `&[u8]` step lives in `boot`, the only module allowed
/// to write `unsafe`; everything after it is here, where the host can test it.
/// A payload that is not UTF-8 drops the WHOLE call — no half rule is
/// installed, [`shared`] is not consulted (so `fetch` does not run and no
/// context is made), and nothing panics across the component boundary. Answers
/// whether the rule was installed (the C symbol itself returns nothing).
///
/// Rule semantics are [`ResourceContext::rewrite`]'s: first match in install
/// order wins, one pass only.
pub fn wire_rewrite(fetch: impl FnOnce() -> Fetch, from: &[u8], to: &[u8]) -> bool {
    let (Ok(from), Ok(to)) = (std::str::from_utf8(from), std::str::from_utf8(to)) else {
        return false;
    };
    install_rewrite(fetch, from, to);
    true
}

/// The pure half of `tairitsu_component_resource_provide` (the
/// `resource-provide` WIT export): validate the URL as UTF-8 and store the
/// bytes of a `list<u8>` through [`install_provide`].
///
/// The bytes are arbitrary binary — no UTF-8 check, no transform — and are
/// keyed by the URL as [`ResourceContext::provide`] says. A URL that is not
/// UTF-8 drops the call: the copy is not stored, [`shared`] is not consulted,
/// nothing panics. Answers whether the copy was stored.
pub fn wire_provide(fetch: impl FnOnce() -> Fetch, url: &[u8], bytes: &[u8]) -> bool {
    let Ok(url) = std::str::from_utf8(url) else {
        return false;
    };
    install_provide(fetch, url, bytes.to_vec());
    true
}

/// The pure half of `tairitsu_component_resource_clear` (the
/// `resource-clear` WIT export): validate the URL as UTF-8 and answer the
/// context's [`ResourceContext::clear`] through [`install_clear`]; `boot` maps
/// the bool to the C `i32` (`0` = false, non-zero = true).
///
/// A URL that is not UTF-8 drops the call and answers `false` (nothing was
/// removed): no conforming call could have installed such a URL, [`shared`] is
/// not consulted, and nothing panics.
pub fn wire_clear(fetch: impl FnOnce() -> Fetch, url: &[u8]) -> bool {
    let Ok(url) = std::str::from_utf8(url) else {
        return false;
    };
    install_clear(fetch, url)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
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

    // An external image is not a special URL: a mirror rule, a provided copy
    // and the cache apply to the resolved `images[].uri` file exactly as they do
    // to the scene and the glb. (The whole chain is driven in `load`'s tests.)
    //
    // MUT:external-image-not-rewritten — resolving the image request without
    // the rewrite reds the fetch order (the mirror URL) and the cached key.
    #[test]
    fn an_external_image_url_uses_the_same_rewrite_provide_and_cache() {
        let (fetch, urls) =
            fake_fetch(vec![("https://mirror.example/albedo.png", b"mirror image")]);
        let mut context = ResourceContext::new(fetch);
        context.rewrite("albedo.png", "https://mirror.example/albedo.png");
        assert_eq!(
            get(&mut context, "albedo.png").as_deref(),
            Ok(&b"mirror image"[..]),
            "the mirror answered the image"
        );
        assert_eq!(*urls.borrow(), ["https://mirror.example/albedo.png"]);
        assert_eq!(
            context
                .cached("https://mirror.example/albedo.png")
                .as_deref(),
            Some(&b"mirror image"[..]),
            "the cache is keyed by the resolved URL"
        );
        // A provided copy of the resolved URL is consulted after the cache:
        // providing one now does not override the cached bytes until clear.
        context.provide("https://mirror.example/albedo.png", b"page copy".to_vec());
        assert_eq!(
            get(&mut context, "albedo.png").as_deref(),
            Ok(&b"mirror image"[..]),
            "the cache is checked before the provided copy"
        );
        assert_eq!(urls.borrow().len(), 1);
        // clear removes BOTH the cache entry and the provided copy, so the
        // next request goes back to the mirror.
        assert!(context.clear("https://mirror.example/albedo.png"));
        assert_eq!(context.cached("https://mirror.example/albedo.png"), None);
        assert_eq!(
            get(&mut context, "albedo.png").as_deref(),
            Ok(&b"mirror image"[..])
        );
        assert_eq!(urls.borrow().len(), 2);
        // And a copy provided for the resolved URL answers the image without a
        // fetch once the cache entry is gone.
        assert!(context.clear("https://mirror.example/albedo.png"));
        context.provide("https://mirror.example/albedo.png", b"page copy".to_vec());
        assert_eq!(
            get(&mut context, "albedo.png").as_deref(),
            Ok(&b"page copy"[..]),
            "the provided copy answers the image"
        );
        assert_eq!(urls.borrow().len(), 2);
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

    // The context the boot fetches through and the context the page's hooks
    // write are one object, made on first use: the first entry point supplies
    // the fetch seam and every later call gets that context back without
    // running its own initializer.
    //
    // MUT:shared-does-not-store — dropping the `*slot.borrow_mut() = Some(..)`
    // store reds this test: the second call finds an empty slot and runs its
    // initializer, which panics ("the shared context exists; the initializer
    // must not run again").
    // MUT:shared-recreated-per-call — replacing the stored context with a
    // fresh one on every call reds the same way (a fresh context needs an
    // initializer, and the second one panics).
    // MUT:shared-runs-the-initializer-again — consulting `fetch()` even when
    // a context exists reds the same panic.
    #[test]
    fn the_shared_context_is_created_once_with_the_first_fetch_seam() {
        let created = Rc::new(Cell::new(0));
        let counter = Rc::clone(&created);
        let (fetch, urls) = fake_fetch(vec![("cube.glb", b"bytes")]);
        let first = shared(|| {
            counter.set(counter.get() + 1);
            fetch
        });
        let second = shared(|| -> Fetch {
            panic!("the shared context exists; the initializer must not run again")
        });
        assert!(
            Rc::ptr_eq(&first, &second),
            "the boot and the hooks share one context"
        );
        assert_eq!(created.get(), 1, "the fetch seam was built once");
        let mut borrowed = first.borrow_mut();
        assert_eq!(
            get(&mut borrowed, "cube.glb").as_deref(),
            Ok(&b"bytes"[..]),
            "and it is the context that fetches"
        );
        assert_eq!(urls.borrow().len(), 1);
    }

    // The slot is thread-local, not a process-wide singleton: two host threads
    // that call `shared` (their first call may be concurrent) build a context
    // each, and neither can overwrite the other's. A process-wide slot (a `OnceLock` or
    // any single cell) would hand the second thread the first thread's context
    // instead: the second thread's "already exists" initializer would run (and
    // panic), and the per-thread record below would hold one entry, not two.
    // The contexts never leave their threads — the handle is `!Send`, pinned by
    // the `compile_fail` doctest on `shared` — so the threads share only plain
    // `Send` values.
    //
    // (The harness runs each #[test] on its own thread, which is also why every
    // test in this module finds an empty slot when it calls `shared`.)
    //
    // The discriminating change (a process-wide slot) is not expressible as a
    // small edit: `ResourceContext` is `!Send` by design (`Rc` fields, a
    // `Box<dyn Fn>` fetch), so no safe `static` can hold it — that is option (b)
    // from the residual, and it would change the handle type the rest of the
    // crate uses. Were one introduced anyway, this test reds it
    // twice over: the second thread's panicking initializer runs, and the
    // per-thread record ends up with one entry instead of two.
    #[test]
    fn the_shared_context_is_one_per_thread_never_process_wide() {
        use std::sync::{Arc, Mutex};

        let per_thread: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let per_thread = Arc::clone(&per_thread);
                std::thread::spawn(move || {
                    let created = Rc::new(Cell::new(0u32));
                    let counter = Rc::clone(&created);
                    let (fetch, urls) = fake_fetch(vec![("cube.glb", b"bytes")]);
                    let first = shared(|| {
                        counter.set(counter.get() + 1);
                        fetch
                    });
                    let second = shared(|| -> Fetch {
                        panic!("this thread's context already exists; the initializer must not run again")
                    });
                    assert!(
                        Rc::ptr_eq(&first, &second),
                        "repeat calls on one thread return the same context"
                    );
                    assert_eq!(created.get(), 1, "the initializer ran once on this thread");
                    // Use the context on the thread that made it.
                    let mut borrowed = first.borrow_mut();
                    assert_eq!(
                        get(&mut borrowed, "cube.glb").as_deref(),
                        Ok(&b"bytes"[..]),
                        "the thread's own context fetches"
                    );
                    assert_eq!(urls.borrow().len(), 1, "and fetched once");
                    per_thread
                        .lock()
                        .expect("the per-thread record is not poisoned")
                        .push(created.get());
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("the thread ran to completion");
        }
        assert_eq!(
            *per_thread
                .lock()
                .expect("the per-thread record is not poisoned"),
            [1, 1],
            "each thread built its own context exactly once"
        );
    }

    // The page may install a hook before `lifecycle.start` (which is what
    // calls `tairitsu_component_bootstrap`): the hook call must CREATE the
    // shared context, not wait for the boot, and the boot must then take that
    // same context with the rule still installed.
    //
    // MUT:install-noop-without-a-boot — returning early (or ignoring the write)
    // when no context exists reds the rewritten-URL assertion (and the boot's
    // initializer below panics because the context was never created).
    #[test]
    fn a_hook_installed_before_the_boot_creates_the_context_the_boot_then_uses() {
        let (fetch, urls) = fake_fetch(Vec::new());
        install_rewrite(|| fetch, "cube.glb", "https://mirror.example/cube.glb");
        let context = shared(|| -> Fetch {
            panic!("the hook created the shared context; the boot adopts it")
        });
        assert_eq!(
            context.borrow().final_url("cube.glb"),
            "https://mirror.example/cube.glb",
            "the rule installed before the boot is in force"
        );
        assert!(urls.borrow().is_empty(), "nothing was fetched yet");
    }

    // The provide hook writes the copy into the shared context; a request
    // through that context is answered from it without touching the fetch.
    //
    // MUT:install-provide-not-forwarded — dropping the `provide` call reds the
    // bytes assertion (the fake fetch has no bytes for the URL).
    #[test]
    fn install_provide_writes_the_copy_into_the_shared_context() {
        let (fetch, urls) = fake_fetch(Vec::new());
        install_provide(|| fetch, "cube.toml", b"schema = 1\n".to_vec());
        let context = shared(|| -> Fetch { panic!("install_provide created the shared context") });
        let mut borrowed = context.borrow_mut();
        assert_eq!(
            get(&mut borrowed, "cube.toml").as_deref(),
            Ok(&b"schema = 1\n"[..]),
            "the provided copy answers through the shared context"
        );
        assert!(urls.borrow().is_empty(), "and the fetch never runs");
    }

    // A second provide for the same URL replaces the first copy — through the
    // hooks as through the context, and the context is still the same one.
    //
    // MUT:install-provide-first-wins — taking the first copy instead of the
    // later one in the install path reds the second-copy assertion.
    #[test]
    fn install_provide_again_replaces_the_shared_copy() {
        let (first_fetch, _urls) = fake_fetch(Vec::new());
        install_provide(|| first_fetch, "cube.toml", b"first".to_vec());
        let (second_fetch, _urls) = fake_fetch(Vec::new());
        install_provide(|| second_fetch, "cube.toml", b"second".to_vec());
        let context = shared(|| -> Fetch { panic!("the hooks created the shared context") });
        let mut borrowed = context.borrow_mut();
        assert_eq!(
            get(&mut borrowed, "cube.toml").as_deref(),
            Ok(&b"second"[..]),
            "the later provide wins"
        );
    }

    // The clear hook forwards the context's answer: false for a URL nothing
    // was stored under, true once a copy is there, and false again after the
    // first clear removed it.
    //
    // MUT:install-clear-always-false — answering false unconditionally reds
    // the middle assertion; MUT:install-clear-always-true — answering true
    // unconditionally reds the first and last.
    #[test]
    fn install_clear_answers_whether_it_removed_anything() {
        let (fetch, _urls) = fake_fetch(Vec::new());
        assert!(
            !install_clear(|| fetch, "cube.toml"),
            "nothing to remove before anything is provided"
        );
        let (fetch, _urls) = fake_fetch(Vec::new());
        install_provide(|| fetch, "cube.toml", b"copy".to_vec());
        assert!(
            install_clear(|| -> Fetch { panic!("the context exists") }, "cube.toml"),
            "the provided copy was there to remove"
        );
        assert!(
            !install_clear(|| -> Fetch { panic!("the context exists") }, "cube.toml"),
            "and is gone afterwards"
        );
    }

    /// `boot` compiles only for wasm, so the host cannot call `run`; it can
    /// read its source, and one contract lives there: the boot must take the
    /// SHARED context rather than build a second one — a second context would
    /// never see the hooks a page installed.
    ///
    /// MUT:boot-builds-its-own-context — putting `ResourceContext::new(` back
    /// in `boot` reds the second assertion. The first assertion pins the whole
    /// call shape (the seam argument included): a type alias or a shared()
    /// call with a different seam would still satisfy the weaker
    /// `contains("resource::shared(")` — the seat measured a type-alias +
    /// dead-call mutation slipping past both weaker forms — so count the
    /// exact line and assert it exactly once.
    #[test]
    fn the_boot_takes_the_shared_context_instead_of_building_one() {
        let boot = include_str!("boot.rs");
        let shape = "crate::resource::shared(|| Box::new(tairitsu_web::fetch_bytes))";
        assert_eq!(
            boot.matches(shape).count(),
            1,
            "the boot fetches through the shared context, exactly once: {boot:?}"
        );
        assert!(
            !boot.contains("ResourceContext::new("),
            "and never builds one of its own"
        );
        // The alias escape: park a dead shared() call (which satisfies the
        // count) while constructing a second context through a `type` alias —
        // the seat measured that passing both assertions above, so the pin
        // also demands the canonical adoption spelling and no parked call.
        assert!(
            !boot.contains("let _adopt = crate::resource::shared")
                && !boot.contains("let _ = crate::resource::shared"),
            "the shared context is adopted, not parked in a dead call"
        );
        assert!(
            boot.contains("let resources = crate::resource::shared("),
            "the adoption has the canonical spelling"
        );
    }

    /// An initializer that records that it ran. A dropped consumer call must
    /// not run it: nothing to install means no context to make.
    fn counting_fetch(counter: &Rc<Cell<u32>>) -> impl FnOnce() -> Fetch {
        let counter = Rc::clone(counter);
        move || {
            counter.set(counter.get() + 1);
            fake_fetch(Vec::new()).0
        }
    }

    // The consumer symbols' pure half: a valid pair installs the rule on the
    // shared context; a payload that is not UTF-8 drops the WHOLE call — no
    // half rule, and the context is not even created (the initializer does not
    // run), because an `extern "C"` symbol must not panic across the component
    // boundary.
    //
    // MUT:wire-rewrite-lossy-decodes — `String::from_utf8_lossy` on either
    // payload reds the drop assertions (the call would succeed with U+FFFD)
    // and the initializer-count assertion;
    // MUT:wire-rewrite-half-a-rule — installing the valid `from` when `to` is
    // not UTF-8 reds this test twice over: the dropped call creates the context
    // (the initializer-count assertion) and leaves half a rule behind (the
    // installed-no-rule assertion);
    // MUT:wire-rewrite-does-not-install — dropping the install reds the
    // first-match assertion;
    // MUT:wire-rewrite-creates-the-context-on-a-dropped-call — consulting
    // `shared` before the UTF-8 check reds the initializer-count assertion.
    #[test]
    fn wire_rewrite_installs_a_valid_pair_and_drops_a_non_utf8_payload() {
        let created: Rc<Cell<u32>> = Rc::new(Cell::new(0));
        let bad = [0xffu8, 0xfe];
        assert!(
            !wire_rewrite(counting_fetch(&created), b"cube.glb", &bad),
            "a non-UTF-8 `to` drops the call"
        );
        assert!(
            !wire_rewrite(counting_fetch(&created), &bad, b"https://mirror.example/"),
            "a non-UTF-8 `from` drops the call"
        );
        assert_eq!(created.get(), 0, "and no dropped call makes the context");
        let (fetch, urls) = fake_fetch(vec![("https://mirror.example/cube.glb", b"mirrored")]);
        assert!(
            wire_rewrite(|| fetch, b"cube.glb", b"https://mirror.example/cube.glb"),
            "a valid pair installs"
        );
        let context = shared(|| -> Fetch { panic!("wire_rewrite created the shared context") });
        let mut borrowed = context.borrow_mut();
        assert_eq!(
            borrowed.final_url("cube.glb"),
            "https://mirror.example/cube.glb",
            "the valid rule is in force"
        );
        assert_eq!(
            borrowed.final_url("other.glb"),
            "other.glb",
            "the dropped calls installed no rule"
        );
        assert_eq!(
            get(&mut borrowed, "cube.glb").as_deref(),
            Ok(&b"mirrored"[..]),
            "and the rule answers the fetch"
        );
        assert_eq!(urls.borrow().len(), 1);
    }

    // The provide forwarder stores arbitrary bytes with no UTF-8 check on them,
    // keys the copy by the URL as the WIT function says, and drops a non-UTF-8
    // URL without making a context. An empty payload (`len == 0` at the ABI)
    // is an empty copy, not a failure.
    //
    // MUT:wire-provide-requires-utf8-bytes — adding a UTF-8 check on the bytes
    // reds the binary-bytes assertion (the copy would not be stored);
    // MUT:wire-provide-accepts-a-non-utf8-url — a lossy URL decode reds the
    // dropped-call assertion and the initializer-count assertion;
    // MUT:wire-provide-not-forwarded — dropping the install reds every
    // bytes assertion.
    #[test]
    fn wire_provide_keeps_binary_bytes_and_drops_a_non_utf8_url() {
        let created: Rc<Cell<u32>> = Rc::new(Cell::new(0));
        assert!(
            !wire_provide(counting_fetch(&created), &[0xffu8, 0xfe], b"junk"),
            "a non-UTF-8 URL drops the call"
        );
        assert_eq!(created.get(), 0, "and does not make the context");
        let (fetch, urls) = fake_fetch(Vec::new());
        assert!(
            wire_provide(|| fetch, b"scene.toml", b"schema = 1\n"),
            "a valid URL stores the copy"
        );
        assert!(
            wire_provide(
                || -> Fetch { panic!("the context exists") },
                b"binary.bin",
                &[0xff, 0x00, 0xfe]
            ),
            "the bytes are a `list<u8>`: binary is kept, not rejected"
        );
        assert!(
            wire_provide(
                || -> Fetch { panic!("the context exists") },
                b"empty.bin",
                b""
            ),
            "an empty payload is an empty copy, not a failure"
        );
        let context = shared(|| -> Fetch { panic!("wire_provide created the shared context") });
        let mut borrowed = context.borrow_mut();
        assert_eq!(
            get(&mut borrowed, "scene.toml").as_deref(),
            Ok(&b"schema = 1\n"[..]),
            "the text copy answers"
        );
        assert_eq!(
            get(&mut borrowed, "binary.bin").as_deref(),
            Ok(&[0xff, 0x00, 0xfe][..]),
            "the binary copy arrives byte for byte"
        );
        assert_eq!(
            get(&mut borrowed, "empty.bin").as_deref(),
            Ok(&b""[..]),
            "the empty copy arrives empty"
        );
        assert!(urls.borrow().is_empty(), "none of these reached the fetch");
    }

    // The clear forwarder hands the context's answer back — the C symbol maps
    // the bool to `i32` — and drops a non-UTF-8 URL answering false without
    // making a context.
    //
    // MUT:wire-clear-always-false — answering false unconditionally reds the
    // removed assertion; MUT:wire-clear-always-true — answering true reds the
    // nothing-to-remove and non-UTF-8 assertions; MUT:wire-clear-not-forwarded
    // — dropping the `install_clear` call reds the nothing-to-remove assertion
    // first;
    // MUT:wire-clear-creates-the-context-on-a-dropped-call — consulting
    // `shared` before the UTF-8 check reds the initializer-count assertion.
    #[test]
    fn wire_clear_answers_the_context_and_drops_a_non_utf8_url() {
        let created: Rc<Cell<u32>> = Rc::new(Cell::new(0));
        assert!(
            !wire_clear(counting_fetch(&created), &[0xffu8, 0xfe]),
            "a non-UTF-8 URL answers false (nothing was removed)"
        );
        assert_eq!(created.get(), 0, "and does not make the context");
        let (fetch, _urls) = fake_fetch(Vec::new());
        assert!(
            !wire_clear(|| fetch, b"cube.toml"),
            "nothing to remove before anything is provided"
        );
        let (fetch, _urls) = fake_fetch(Vec::new());
        wire_provide(|| fetch, b"cube.toml", b"copy");
        assert!(
            !wire_clear(
                || -> Fetch { panic!("the context exists") },
                &[0xffu8, 0xfe]
            ),
            "a non-UTF-8 URL removes nothing even with a copy stored"
        );
        assert!(
            wire_clear(|| -> Fetch { panic!("the context exists") }, b"cube.toml"),
            "the provided copy was there to remove"
        );
        assert!(
            !wire_clear(|| -> Fetch { panic!("the context exists") }, b"cube.toml"),
            "and is gone afterwards"
        );
    }

    /// The text of a `pub extern "C" fn <name>(…)` declaration in `source`,
    /// from `pub` through the return type (`{` excluded), so a signature can
    /// be compared regardless of where rustfmt breaks the lines.
    fn declarator<'a>(source: &'a str, marker: &str) -> (usize, &'a str) {
        let start = source
            .find(marker)
            .unwrap_or_else(|| panic!("the export {marker} is defined"));
        let rest = &source[start..];
        let close = rest.find(')').expect("the parameter list closes");
        let after = &rest[close + 1..];
        let end = after
            .find('{')
            .or_else(|| after.find(';'))
            .expect("the signature ends");
        (start, &rest[..close + 1 + end])
    }

    /// Collapse runs of whitespace and the formatting rustfmt leaves inside a
    /// multi-line parameter list (the space after `(`, the trailing comma
    /// before `)`), so both spellings compare equal.
    fn compact(signature: &str) -> String {
        signature
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace("( ", "(")
            .replace(" )", ")")
            .replace(",)", ")")
    }

    /// The consumer half of tairitsu's `consumer-resource-hooks` seam: the
    /// three C symbols `tairitsu-web`'s forwarding arm declares (tairitsu
    /// `packages/web/src/wit_platform.rs`, the `unsafe extern "C"` block under
    /// `#[cfg(feature = "consumer-resource-hooks")]`) are defined in `boot`
    /// with the same names and the same parameter and return types. `boot`
    /// compiles only for wasm, so the host reads its source; the wasm build is
    /// the ABI proof — a name tairitsu does not resolve fails the link with an
    /// undefined reference, and exporting the three again under the world's
    /// names fails it with `duplicate symbol`.
    ///
    /// The signatures compared here are spelled exactly as tairitsu's extern
    /// block spells them (`from_ptr`/`from_len`, `to_ptr`/`to_len`;
    /// `url_ptr`/`url_len`, `bytes_ptr`/`bytes_len`; `-> i32`), so a change
    /// on either side has to be matched on the other.
    ///
    /// MUT:wire-symbol-name-typo — renaming a symbol, or defining a second
    /// function under the tairitsu spelling, reds the exact-count and
    /// declarator assertions (the wasm link would fail too);
    /// MUT:wire-symbol-loses-no-mangle — dropping `#[unsafe(no_mangle)]` reds
    /// the attribute assertion (the symbol would not carry its C name);
    /// MUT:wire-symbol-wrong-type — `from_len: u32` or a missing `-> i32` reds
    /// the declarator assertion.
    #[test]
    fn the_three_resource_symbols_match_the_tairitsu_forwarding_arm() {
        let boot = include_str!("boot.rs");
        let signatures = [
            (
                "tairitsu_component_resource_rewrite",
                "pub extern \"C\" fn tairitsu_component_resource_rewrite(from_ptr: *const u8, from_len: usize, to_ptr: *const u8, to_len: usize)",
            ),
            (
                "tairitsu_component_resource_provide",
                "pub extern \"C\" fn tairitsu_component_resource_provide(url_ptr: *const u8, url_len: usize, bytes_ptr: *const u8, bytes_len: usize)",
            ),
            (
                "tairitsu_component_resource_clear",
                "pub extern \"C\" fn tairitsu_component_resource_clear(url_ptr: *const u8, url_len: usize) -> i32",
            ),
        ];
        for (name, signature) in signatures {
            assert_eq!(
                boot.matches(&format!("fn {name}(")).count(),
                1,
                "{name} is defined exactly once"
            );
            let (start, declaration) = declarator(boot, &format!("pub extern \"C\" fn {name}("));
            assert_eq!(
                compact(declaration),
                compact(signature),
                "{name} keeps the tairitsu forwarding arm's ABI"
            );
            assert!(
                boot[..start].trim_end().ends_with("#[unsafe(no_mangle)]"),
                "{name} is exported under its C name"
            );
        }
        // Each symbol forwards into its pure half, and every entry point of
        // the component hands the shared context the same fetch seam.
        //
        // MUT:wire-seam-drifts — the count-per-helper is what stops a swap of
        // two same-ABI helpers (rewrite <-> provide) from staying green; the
        // seam count (4) is what keeps all four entry points on one fetch.
        for helper in ["wire_rewrite", "wire_provide", "wire_clear"] {
            assert_eq!(
                boot.matches(&format!("crate::resource::{helper}(")).count(),
                1,
                "the {helper} forwarder is called exactly once"
            );
        }
        assert_eq!(
            boot.matches("|| Box::new(tairitsu_web::fetch_bytes)")
                .count(),
            4,
            "the boot and the three hooks hand over the same fetch seam"
        );
        assert!(
            boot.contains("i32::from(removed)"),
            "the clear symbol maps wire_clear's bool to the C i32 answer"
        );
    }
}
