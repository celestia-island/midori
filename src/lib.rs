//! midori — scenes described in configuration files, interpreted by plugins,
//! rendered with Bevy.
//!
//! A scene is one TOML document. The engine reads it, resolves every node to
//! the plugin that owns its kind, and that plugin parses the node's own
//! configuration and renders it. Adding a feature means adding a plugin; scene
//! files can use the new kinds immediately.
//!
//! This crate is the one dependency an application needs: it re-exports the
//! [scene envelope](midori_scene), the [plugin contract](midori_plugin), the
//! [engine](midori_engine) and the official plugins, and assembles the official
//! plugins into a registry with [`official_plugins`].
//!
//! ```no_run
//! use bevy::{app::prelude::*, DefaultPlugins};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let scene = midori::SceneDocument::load("scenes/hello.toml")?;
//! let registry = midori::official_plugins()?;
//! let mut app = App::new();
//! app.add_plugins(DefaultPlugins.set(midori_engine::window_plugin(&scene)));
//! app.add_plugins(midori_engine::MidoriPlugin::new(scene, registry));
//! app.run();
//! # Ok(()) }
//! ```

#![forbid(unsafe_code)]

pub use midori_audio::{AudioClock, FrameDecision, FramePacer, SyncReport, measure};
pub use midori_engine;
pub use midori_mcp::{SceneState, ToolError, ToolSpec, tools};
pub use midori_plugin;
pub use midori_plugin::{PluginRegistry, RegistryError, SceneDocument, SceneNode};
pub use midori_plugin_anim::AnimPlugin;
pub use midori_plugin_light::LightPlugin;
pub use midori_plugin_model::ModelPlugin;
pub use midori_plugin_particles::ParticlesPlugin;
pub use midori_plugin_physics::PhysicsPlugin;
pub use midori_plugin_shape::ShapePlugin;
pub use midori_plugin_sound::SoundPlugin;
pub use midori_plugin_ui::UiPlugin;
pub use midori_scene;

/// Every official plugin, in one registry: [`UiPlugin`], [`ShapePlugin`],
/// [`ModelPlugin`], [`LightPlugin`], [`SoundPlugin`], [`AnimPlugin`],
/// [`ParticlesPlugin`] and [`PhysicsPlugin`].
pub fn official_plugins() -> Result<PluginRegistry, RegistryError> {
    let mut registry = PluginRegistry::empty();
    registry.register(UiPlugin::new())?;
    registry.register(ShapePlugin::new())?;
    registry.register(ModelPlugin::new())?;
    registry.register(LightPlugin::new())?;
    registry.register(SoundPlugin::new())?;
    registry.register(AnimPlugin::new())?;
    registry.register(ParticlesPlugin::new())?;
    registry.register(PhysicsPlugin::new())?;
    Ok(registry)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::path::{Path, PathBuf};

    use super::*;

    /// The namespaces owned by the official plugins. The scene envelope, the
    /// plugin contract and the engine must not know them: a kind is meaningful
    /// only to the plugin that owns it.
    const NAMESPACES: [&str; 7] = [
        "ui",
        "shape",
        "sound",
        "anim",
        "particles",
        "physics",
        "light",
    ];

    /// Where those crates live, relative to the workspace root. Only `src/`
    /// is scanned: a crate's `tests/` directory is test code without a
    /// `#[cfg(test)]` marker, and the CLI is where the official plugins are
    /// assembled, so both are out of scope by definition.
    const KIND_AGNOSTIC_SOURCES: [&str; 3] = [
        "packages/midori-scene/src",
        "packages/midori-plugin/src",
        "packages/midori-engine/src",
    ];

    /// What a plugin may depend on: the contract and Bevy, plus the two
    /// crates the contract's config types are built on.
    ///
    /// `serde_json` was admitted for one commit, to read a glTF's scenes
    /// table, on the grounds that Bevy's `gltf` re-export lacks the `import`
    /// feature and so `Gltf::from_slice` is unavailable. Both halves were true
    /// and the conclusion was not: what is *not* gated is the JSON schema
    /// (`bevy::gltf::gltf::json::Root`) and the loader's own deserialiser
    /// (`json::deserialize::from_slice`), which is what the plugin uses now —
    /// the same schema the loader reads, and no second JSON crate in a plugin.
    /// `rapier3d` is here on purpose, and it is not a precedent for anything
    /// else: a physics plugin's whole job is to run a physics engine, and there
    /// is no way to do it through Bevy without `bevy_rapier`, which would be a
    /// second opinion about how the scene's kinds are interpreted. What the
    /// list is *for* — a plugin may not reach into the engine, the CLI, the
    /// scene crate or another plugin — is unchanged: rapier is none of those.
    /// `midori-anim-core` is the animation maths split out of `anim.*` so it can
    /// compile on `wasm32-wasip2`; it is contract-layer like `midori-plugin`,
    /// and the anim plugin reaches it the same way it reaches the contract.
    const PLUGIN_DEPENDENCIES: [&str; 6] = [
        "bevy",
        "midori-plugin",
        "midori-anim-core",
        "serde",
        "thiserror",
        "rapier3d",
    ];

    /// Every `.rs` file under `dir`, recursively, in a stable order.
    fn rust_files(dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let mut queue = vec![dir.to_path_buf()];
        while let Some(next) = queue.pop() {
            for entry in std::fs::read_dir(next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    queue.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    files.push(path);
                }
            }
        }
        files.sort();
        files
    }

    // ---- reading a Rust source file as top-level items ----------------------

    /// A top-level item of a Rust source file: its header line and every
    /// line up to the next item, each with its line number (1-based).
    struct Item<'a> {
        /// Whether an attribute compiled it out of everything but tests.
        test_only: bool,
        lines: Vec<(usize, &'a str)>,
    }

    /// Where the scanner is, between two characters of a source file.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Inside {
        Code,
        /// An ordinary string literal, which may continue onto the next line.
        String,
        Char,
        /// A raw string literal closed by that many `#`.
        Raw(usize),
        /// A block comment, nested that deep (`/*` nests in Rust).
        BlockComment(usize),
    }

    /// One line of a source file, as the scanner sees it.
    struct Line<'a> {
        raw: &'a str,
        /// Whether the line begins outside every literal and comment.
        starts_in_code: bool,
        /// The line with its comments left out; string literals are kept.
        code: String,
        /// The line with its comments left out and the inside of every
        /// literal blanked: what is left shows the code's structure, so a
        /// bracket inside a string never counts as one.
        skeleton: String,
    }

    /// Scans a source file from `inside`, and says where it ends.
    ///
    /// Text the compiler treats as opaque can start a line at column 0
    /// without starting anything — a multi-line raw string, an ordinary
    /// string continued with a trailing `\`, a block comment — and a `//`
    /// inside a string is not a comment. So "is this code?" cannot be
    /// answered a line at a time: the scanner's position is carried across
    /// line breaks, and block comments nest.
    fn scan_from(text: &str, mut inside: Inside) -> (Vec<Line<'_>>, Inside) {
        let mut lines = Vec::new();
        for raw in text.lines() {
            let starts_in_code = inside == Inside::Code;
            let chars: Vec<char> = raw.chars().collect();
            let mut code = String::with_capacity(raw.len());
            let mut skeleton = String::with_capacity(raw.len());
            // A character of code: kept in both views.
            macro_rules! keep {
                ($c:expr) => {{
                    code.push($c);
                    skeleton.push($c);
                }};
            }
            // A character of a comment: blank in both views.
            macro_rules! blank {
                ($n:expr) => {{
                    for _ in 0..$n {
                        code.push(' ');
                        skeleton.push(' ');
                    }
                }};
            }
            // A character inside a literal: kept in `code`, blank in
            // `skeleton`.
            macro_rules! literal {
                ($c:expr) => {{
                    code.push($c);
                    skeleton.push(' ');
                }};
            }
            let mut i = 0;
            while i < chars.len() {
                match inside {
                    Inside::BlockComment(depth) if chars[i..].starts_with(&['/', '*'][..]) => {
                        blank!(2);
                        i += 2;
                        inside = Inside::BlockComment(depth + 1);
                    }
                    Inside::BlockComment(depth) if chars[i..].starts_with(&['*', '/'][..]) => {
                        blank!(2);
                        i += 2;
                        inside = if depth > 1 {
                            Inside::BlockComment(depth - 1)
                        } else {
                            Inside::Code
                        };
                    }
                    Inside::BlockComment(_) => {
                        blank!(1);
                        i += 1;
                    }
                    Inside::Raw(hashes) => {
                        let mut close = vec!['"'];
                        close.extend(std::iter::repeat_n('#', hashes));
                        // Closed when the closing delimiter is found — even
                        // when it ends the line, as `)"#` on a line of its
                        // own usually does.
                        match chars[i..]
                            .windows(close.len())
                            .position(|window| window == close)
                        {
                            Some(at) => {
                                let end = i + at + close.len();
                                for &c in &chars[i..end] {
                                    literal!(c);
                                }
                                inside = Inside::Code;
                                i = end;
                            }
                            None => {
                                for &c in &chars[i..] {
                                    literal!(c);
                                }
                                i = chars.len();
                            }
                        }
                    }
                    Inside::String | Inside::Char => {
                        let closing = match inside {
                            Inside::String => '"',
                            _ => '\'',
                        };
                        if chars[i] == '\\' {
                            // An escaped character; at the end of a line it
                            // continues the literal onto the next one.
                            literal!(chars[i]);
                            if let Some(&escaped) = chars.get(i + 1) {
                                literal!(escaped);
                            }
                            i += 2;
                        } else {
                            let c = chars[i];
                            literal!(c);
                            if c == closing {
                                inside = Inside::Code;
                            }
                            i += 1;
                        }
                    }
                    Inside::Code => {
                        let pair = chars.get(i..i + 2).map(|w| [w[0], w[1]]);
                        if pair == Some(['/', '/']) {
                            // A line comment: the rest of the line is prose.
                            break;
                        }
                        if pair == Some(['/', '*']) {
                            blank!(2);
                            i += 2;
                            inside = Inside::BlockComment(1);
                        } else if chars[i] == '"' {
                            keep!('"');
                            inside = Inside::String;
                            i += 1;
                        } else if chars[i] == '\'' && is_char_literal(&chars, i) {
                            keep!('\'');
                            inside = Inside::Char;
                            i += 1;
                        } else if let Some(hashes) = raw_string_opening(&chars, i) {
                            let end = i + 2 + hashes;
                            for &c in &chars[i..end] {
                                keep!(c);
                            }
                            i = end;
                            inside = Inside::Raw(hashes);
                        } else {
                            keep!(chars[i]);
                            i += 1;
                        }
                    }
                }
            }
            lines.push(Line {
                raw,
                starts_in_code,
                code,
                skeleton,
            });
        }
        (lines, inside)
    }

    /// Scans a source file from its first character.
    fn scan(text: &str) -> Vec<Line<'_>> {
        scan_from(text, Inside::Code).0
    }

    /// Whether a source file ends outside every literal and comment. Valid
    /// Rust always does; a file that does not hides its tail from any
    /// line-based reading, so the guards refuse to vouch for it.
    fn ends_in_code(text: &str) -> bool {
        scan_from(text, Inside::Code).1 == Inside::Code
    }

    /// Whether the `'` at `at` opens a character literal rather than a
    /// lifetime: `'x'`, or `'\…'`.
    fn is_char_literal(chars: &[char], at: usize) -> bool {
        match chars.get(at + 1) {
            Some('\\') => true,
            Some(_) => chars.get(at + 2) == Some(&'\''),
            None => false,
        }
    }

    /// If the `r` at `at` opens a raw string literal (`r#"`, `r##"`, `br#"`…),
    /// how many `#` close it.
    fn raw_string_opening(chars: &[char], at: usize) -> Option<usize> {
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if chars[at] != 'r' {
            return None;
        }
        let at_start = at == 0 || !is_name(chars[at - 1]);
        let after_b = at >= 2 && chars[at - 1] == 'b' && !is_name(chars[at - 2]);
        if !(at_start || after_b) {
            return None;
        }
        let mut j = at + 1;
        while chars.get(j) == Some(&'#') {
            j += 1;
        }
        (chars.get(j) == Some(&'"')).then_some(j - at - 1)
    }

    // ---- reading `cfg(...)` --------------------------------------------------

    /// Whether a condition can hold in a build where `test` is off.
    ///
    /// Everything but `test` is unknown — a feature may or may not be on,
    /// the target is what it is — so this is Kleene's three-valued logic:
    /// the answer is `No` only when no setting of the unknowns makes the
    /// condition true.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum WithoutTest {
        No,
        Perhaps,
        Yes,
    }

    /// A reader for the inside of a `cfg(…)`.
    struct Condition {
        chars: Vec<char>,
        at: usize,
    }

    impl Condition {
        fn new(text: &str) -> Self {
            Self {
                chars: text.chars().collect(),
                at: 0,
            }
        }

        fn skip_space(&mut self) {
            while self
                .chars
                .get(self.at)
                .is_some_and(char::is_ascii_whitespace)
            {
                self.at += 1;
            }
        }

        fn peek(&mut self) -> Option<char> {
            self.skip_space();
            self.chars.get(self.at).copied()
        }

        fn eat(&mut self, expected: char) -> bool {
            if self.peek() == Some(expected) {
                self.at += 1;
                true
            } else {
                false
            }
        }

        /// `Some` when `expected` comes next, `None` when it does not.
        fn expect(&mut self, expected: char) -> Option<()> {
            self.eat(expected).then_some(())
        }

        fn word(&mut self) -> Option<String> {
            self.skip_space();
            let start = self.at;
            while self
                .chars
                .get(self.at)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                self.at += 1;
            }
            (self.at > start).then(|| self.chars[start..self.at].iter().collect())
        }

        /// A quoted string, quotes removed.
        fn quoted(&mut self) -> Option<String> {
            if !self.eat('"') {
                return None;
            }
            let start = self.at;
            while self.chars.get(self.at).is_some_and(|c| *c != '"') {
                self.at += 1;
            }
            if !self.eat('"') {
                return None;
            }
            Some(self.chars[start..self.at - 1].iter().collect())
        }

        /// One condition: `(…)`, `not(…)`, `all(…)`, `any(…)`, a flag, or
        /// `name = "value"`. `None` when the text is not a condition.
        fn term(&mut self) -> Option<WithoutTest> {
            if self.eat('(') {
                let value = self.term()?;
                return self.eat(')').then_some(value);
            }
            let word = self.word()?;
            match word.as_str() {
                "not" => {
                    self.expect('(')?;
                    let value = self.term()?;
                    self.expect(')')?;
                    Some(match value {
                        WithoutTest::No => WithoutTest::Yes,
                        WithoutTest::Perhaps => WithoutTest::Perhaps,
                        WithoutTest::Yes => WithoutTest::No,
                    })
                }
                "all" | "any" => {
                    let all = word == "all";
                    self.expect('(')?;
                    let mut fold = if all {
                        WithoutTest::Yes
                    } else {
                        WithoutTest::No
                    };
                    loop {
                        let value = self.term()?;
                        fold = combine(fold, value, all);
                        // Arguments are comma-separated; a trailing comma
                        // before the closing bracket is allowed.
                        if !self.eat(',') || self.peek() == Some(')') {
                            break;
                        }
                    }
                    self.expect(')')?;
                    Some(fold)
                }
                "test" => Some(WithoutTest::No),
                _ => {
                    // `name = "value"`: a feature, a target property.
                    if self.eat('=') {
                        self.quoted()?;
                    }
                    Some(WithoutTest::Perhaps)
                }
            }
        }
    }

    /// `a AND b` when `all`, `a OR b` when not, over three values.
    fn combine(a: WithoutTest, b: WithoutTest, all: bool) -> WithoutTest {
        if all {
            match (a, b) {
                (WithoutTest::No, _) | (_, WithoutTest::No) => WithoutTest::No,
                (WithoutTest::Perhaps, _) | (_, WithoutTest::Perhaps) => WithoutTest::Perhaps,
                _ => WithoutTest::Yes,
            }
        } else {
            match (a, b) {
                (WithoutTest::Yes, _) | (_, WithoutTest::Yes) => WithoutTest::Yes,
                (WithoutTest::Perhaps, _) | (_, WithoutTest::Perhaps) => WithoutTest::Perhaps,
                _ => WithoutTest::No,
            }
        }
    }

    /// Whether a `#[cfg(…)]` attribute keeps the item it precedes out of
    /// every build but tests: its condition cannot hold with `test` off.
    ///
    /// Only `#[cfg(…)]` counts. `#[cfg_attr(test, …)]` adds an attribute in
    /// tests and removes nothing from other builds. An unreadable condition
    /// is taken as "it can hold", so the item stays counted as production:
    /// this guard may cry wolf, never fall asleep.
    fn is_test_only_attribute(attribute: &str) -> bool {
        let text = attribute.trim();
        let Some(rest) = text.strip_prefix("#[cfg(") else {
            return false;
        };
        let Some(body) = rest.strip_suffix(")]") else {
            return false;
        };
        let mut condition = Condition::new(body);
        matches!(condition.term(), Some(WithoutTest::No)) && condition.peek().is_none()
    }

    // ---- reading a file as items ---------------------------------------------

    /// The words a top-level item begins with. A line of column 0 that begins
    /// with anything else — `)`, `where`, `{`, `}` — continues the item above.
    const ITEM_WORDS: [&str; 20] = [
        "pub",
        "fn",
        "mod",
        "use",
        "const",
        "static",
        "type",
        "struct",
        "enum",
        "union",
        "trait",
        "impl",
        "unsafe",
        "extern",
        "async",
        "auto",
        "macro_rules",
        "macro",
        "crate",
        "super",
    ];

    /// Whether a line of code begins a top-level item.
    fn begins_item(code: &str) -> bool {
        let text = code.trim_start();
        let first: String = text
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if ITEM_WORDS.contains(&first.as_str()) {
            return true;
        }
        // A macro invocation, by bare name or by path: `name!(…)`, `a::name!`.
        text.split_once('!').is_some_and(|(path, _)| {
            !path.is_empty()
                && path
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
        })
    }

    /// Why a source file cannot be vouched for: its tail is hidden from every
    /// line-based reading.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Unreadable {
        /// It ends inside a string literal or a comment.
        Literal,
        /// It ends inside an attribute that never closed.
        Attribute,
        /// Its brackets do not balance: a line that continues nothing has
        /// nowhere to belong, and what follows it is swallowed with it.
        Unbalanced,
    }

    impl std::fmt::Display for Unreadable {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Unreadable::Literal => "the file ends inside a literal or a comment",
                Unreadable::Attribute => "the file ends inside an attribute that never closes",
                Unreadable::Unbalanced => {
                    "the file's brackets do not balance: it does not compile, and its tail is hidden"
                }
            }
            .fmt(f)
        }
    }

    /// Where an attribute `depth` brackets deep closes: how many characters
    /// up to and including the closing bracket, if it closes within `skeleton`.
    fn attribute_end(skeleton: &[char], depth: i64) -> Option<usize> {
        let mut depth = depth;
        for (at, &c) in skeleton.iter().enumerate() {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth <= 0 {
                        return Some(at + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The change in bracket nesting a piece of structure makes.
    fn bracket_delta(skeleton: &[char]) -> i64 {
        skeleton
            .iter()
            .map(|c| match c {
                '(' | '[' | '{' => 1,
                ')' | ']' | '}' => -1,
                _ => 0,
            })
            .sum()
    }

    /// What a line starts with when it closes, or opens the body of, the
    /// item above: rustfmt puts a long signature's closing bracket, its
    /// `where` clause's body and a braced value's last bracket at column 0.
    const CLOSERS: [char; 6] = [')', '}', ']', ';', '{', '>'];

    /// Whether a line of code is the `where` clause of the item above.
    fn is_where_clause(code: &str) -> bool {
        code.trim_start()
            .strip_prefix("where")
            .is_some_and(|after| {
                !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
    }

    /// Splits a source file into its top-level items, and says what it could
    /// not read.
    ///
    /// An item begins at a line of column 0, in code, whose first word says
    /// so (see [`begins_item`]). Each line is read left to right: attributes
    /// first — as many as are written there, across lines when one spans them
    /// — then closing brackets, then whatever follows, which is examined like
    /// any other code rather than taken to belong to what came before it on
    /// the line. An item may therefore begin right after the closing brace
    /// of the one above, on the same line.
    /// Doc comments and attributes before an item belong to it as far as
    /// `test_only` goes; as lines they are part of no item, since neither can
    /// name a kind in a way the guard should count. Code at column 0 that is
    /// neither an item's first word nor a continuation is made an item of its
    /// own, and production code: nothing at column 0 falls outside every item.
    fn read_items(text: &str) -> (Vec<Item<'_>>, Option<Unreadable>) {
        let lines = scan(text);
        let mut items: Vec<Item<'_>> = Vec::new();
        let mut current: Option<Item<'_>> = None;
        let mut test_only = false;
        // An attribute read across lines: its text so far, and how many of
        // its brackets are still open.
        let mut attribute: Option<(String, i64)> = None;
        for (index, line) in lines.iter().enumerate() {
            let number = index + 1;
            let raw = line.raw;
            let code: Vec<char> = line.code.chars().collect();
            let skeleton: Vec<char> = line.skeleton.chars().collect();
            let column_zero = !raw.starts_with(char::is_whitespace);
            let blank = line.skeleton.trim().is_empty();

            if attribute.is_none() && !(line.starts_in_code && column_zero) {
                if let Some(item) = current.as_mut() {
                    item.lines.push((number, raw));
                }
                continue;
            }
            let mut at = 0usize;
            // Whether the line began by closing something of the item above.
            let mut closes_above = false;
            loop {
                if let Some((mut read, depth)) = attribute.take() {
                    match attribute_end(&skeleton[at..], depth) {
                        Some(end) => {
                            read.push(' ');
                            read.extend(&code[at..at + end]);
                            if is_test_only_attribute(&read) {
                                test_only = true;
                            }
                            at += end;
                        }
                        None => {
                            read.push(' ');
                            read.extend(&code[at..]);
                            attribute = Some((read, depth + bracket_delta(&skeleton[at..])));
                            break;
                        }
                    }
                }
                while code.get(at).copied().is_some_and(char::is_whitespace) {
                    at += 1;
                }
                if at == code.len() {
                    // A line that did nothing but close belongs to what it
                    // closed.
                    if closes_above && let Some(item) = current.as_mut() {
                        item.lines.push((number, raw));
                    }
                    break;
                }
                let rest: String = code[at..].iter().collect();
                if rest.starts_with("#[") || rest.starts_with("#![") {
                    match attribute_end(&skeleton[at..], 0) {
                        // Closed on this line: read it, then go on with the
                        // rest of the line.
                        Some(end) => {
                            if rest.starts_with("#[") {
                                let written: String = code[at..at + end].iter().collect();
                                if is_test_only_attribute(&written) {
                                    test_only = true;
                                }
                            }
                            at += end;
                            continue;
                        }
                        // Still open: the rest of the line is part of it.
                        None => {
                            attribute = Some((rest, bracket_delta(&skeleton[at..])));
                            break;
                        }
                    }
                }
                if blank {
                    break;
                }
                if CLOSERS.contains(&code[at]) {
                    // The end of the item above — unless an item is written
                    // after it on the same line, which the next turn sees.
                    closes_above = true;
                    at += 1;
                    continue;
                }
                if is_where_clause(&rest) {
                    if let Some(item) = current.as_mut() {
                        item.lines.push((number, raw));
                    }
                    break;
                }
                if begins_item(&rest) {
                    if let Some(item) = current.take() {
                        items.push(item);
                    }
                    current = Some(Item {
                        test_only,
                        lines: vec![(number, raw)],
                    });
                    test_only = false;
                } else if closes_above {
                    // The tail of the item above's signature: `-> T {`.
                    if let Some(item) = current.as_mut() {
                        item.lines.push((number, raw));
                    }
                } else {
                    // Code at column 0 that is nobody's continuation: an item
                    // of its own, and production code.
                    if let Some(item) = current.take() {
                        items.push(item);
                    }
                    current = Some(Item {
                        test_only: false,
                        lines: vec![(number, raw)],
                    });
                }
                break;
            }
        }
        items.extend(current);
        let unreadable = attribute.map(|_| Unreadable::Attribute);
        (items, unreadable)
    }

    /// Splits a source file into its top-level items.
    fn top_level_items(text: &str) -> Vec<Item<'_>> {
        read_items(text).0
    }

    /// Why `text` cannot be vouched for, if it cannot. Valid Rust is always
    /// readable; a file that is not hides its tail from every line-based
    /// reading, so the guards refuse it instead of staying silent.
    fn unreadable(text: &str) -> Option<Unreadable> {
        if !ends_in_code(text) {
            return Some(Unreadable::Literal);
        }
        if let Some(why) = read_items(text).1 {
            return Some(why);
        }
        // Each kind of bracket balances in what compiles — literals and
        // comments are already blanked — and a closer with nothing to close
        // means a line that continues nothing.
        let mut depth = [0i64; 3];
        for line in scan(text) {
            for c in line.skeleton.chars() {
                match c {
                    '(' => depth[0] += 1,
                    ')' => depth[0] -= 1,
                    '[' => depth[1] += 1,
                    ']' => depth[1] -= 1,
                    '{' => depth[2] += 1,
                    '}' => depth[2] -= 1,
                    _ => {}
                }
                if depth.iter().any(|kind| *kind < 0) {
                    return Some(Unreadable::Unbalanced);
                }
            }
        }
        (depth != [0; 3]).then_some(Unreadable::Unbalanced)
    }

    /// The code of `text` that ships in every build, as `(line, source)`:
    /// its items that are not test-only, with comments left out.
    fn production_lines(text: &str) -> Vec<(usize, String)> {
        let lines = scan(text);
        let mut shipped = Vec::new();
        for item in top_level_items(text) {
            if item.test_only {
                continue;
            }
            for (number, _) in item.lines {
                let code = &lines[number - 1].code;
                if !code.trim().is_empty() {
                    shipped.push((number, code.clone()));
                }
            }
        }
        shipped
    }

    /// Where production code names an official kind, as `line: source`.
    fn special_cases(text: &str) -> Vec<String> {
        production_lines(text)
            .into_iter()
            .filter_map(|(number, code)| {
                NAMESPACES
                    .iter()
                    .any(|ns| code.contains(&format!("\"{ns}.")))
                    .then(|| format!("{number}: {}", code.trim()))
            })
            .collect()
    }

    /// Production items that come after a test-only item, as `line: source`.
    ///
    /// Test-only items come last in every file of this repository. That is
    /// what lets a reader trust that nothing after the first `#[cfg(test)]`
    /// ships; checking it here turns the convention into a fact.
    fn production_after_tests(text: &str) -> Vec<String> {
        let mut seen_test_only = false;
        top_level_items(text)
            .into_iter()
            .filter(|item| {
                let after = seen_test_only && !item.test_only;
                seen_test_only |= item.test_only;
                after
            })
            .filter_map(|item| {
                item.lines
                    .first()
                    .map(|(number, line)| format!("{number}: {line}"))
            })
            .collect()
    }

    // ---- reading a Cargo manifest as dependency sections --------------------

    /// One place a manifest declares dependencies.
    #[derive(Debug)]
    struct DependencySection {
        /// Its table header as written, for messages: `[dependencies]`,
        /// `[target.cfg(unix).dependencies]`.
        header: String,
        /// Whether it is part of what the plugin *is*, as opposed to what its
        /// tests or its build script use.
        shipped: bool,
        /// The crate each entry declares: its key, or the `package = "…"` it
        /// renames.
        crates: Vec<String>,
    }

    /// Every dependency section of a manifest, read by a TOML parser.
    ///
    /// A parser, and not a reading of lines: TOML has several ways to write
    /// a section — a table, a platform's table, an inline table, a dotted
    /// key, a quoted name with a dot in it — and what cargo accepts is what
    /// this accepts, by construction. `Err` when the manifest is not TOML.
    fn dependency_sections(manifest: &str) -> Result<Vec<DependencySection>, String> {
        let root: toml::Table = toml::from_str(manifest)
            .map_err(|error| format!("the manifest is not TOML: {error}"))?;
        let mut sections: Vec<DependencySection> = dependency_tables(&root, "").collect();
        if let Some(targets) = member_table(&root, "target") {
            for (target, kinds) in targets
                .iter()
                .filter_map(|(target, kinds)| Some((target.as_str(), kinds.as_table()?)))
            {
                sections.extend(dependency_tables(kinds, &format!("target.{target}.")));
            }
        }
        Ok(sections)
    }

    /// The dependency tables directly under `table`, `prefix` in front of
    /// their names in their headers.
    fn dependency_tables<'a>(
        table: &'a toml::Table,
        prefix: &'a str,
    ) -> impl Iterator<Item = DependencySection> + 'a {
        table
            .iter()
            .filter_map(|(name, value)| Some((name.as_str(), value.as_table()?)))
            .filter(|(name, _)| is_dependency_scope(name))
            .map(move |(name, entries)| DependencySection {
                header: format!("[{prefix}{name}]"),
                shipped: name == "dependencies",
                crates: entries
                    .iter()
                    .map(|(key, value)| renamed_crate(value).unwrap_or(key).to_owned())
                    .collect(),
            })
    }

    /// The table under `table[name]`, when there is one.
    fn member_table<'a>(table: &'a toml::Table, name: &str) -> Option<&'a toml::Table> {
        table.get(name)?.as_table()
    }

    /// Whether a table is one of the three a manifest keeps dependencies in.
    fn is_dependency_scope(name: &str) -> bool {
        matches!(
            name,
            "dependencies" | "dev-dependencies" | "build-dependencies"
        )
    }

    /// The `package = "…"` of a dependency entry, when it renames its crate.
    fn renamed_crate(entry: &toml::Value) -> Option<&str> {
        entry.as_table()?.get("package")?.as_str()
    }

    // ---- the guards ---------------------------------------------------------

    #[test]
    fn the_official_kinds_are_all_owned_exactly_once() {
        let registry = official_plugins().unwrap();
        let kinds: Vec<(&str, &str)> = registry
            .kinds()
            .map(|info| (info.kind, info.plugin))
            .collect();
        assert_eq!(
            kinds,
            [
                ("anim.fsm", "midori-anim"),
                ("anim.morph", "midori-anim"),
                ("anim.rotation", "midori-anim"),
                ("anim.track", "midori-anim"),
                ("anim.vector", "midori-anim"),
                ("light.ambient", "midori-light"),
                ("light.directional", "midori-light"),
                ("light.environment", "midori-light"),
                ("light.headlight", "midori-light"),
                ("light.hemisphere", "midori-light"),
                ("light.point", "midori-light"),
                ("light.rect", "midori-light"),
                ("light.spot", "midori-light"),
                ("model.gltf", "midori-model"),
                ("particles.field", "midori-particles"),
                ("physics.body", "midori-physics"),
                ("physics.world", "midori-physics"),
                ("shape.rect", "midori-shape"),
                ("sound.bus", "midori-sound"),
                ("sound.wav", "midori-sound"),
                ("ui.node", "midori-ui"),
                ("ui.text", "midori-ui"),
            ]
        );
    }

    #[test]
    fn the_engine_and_the_contract_special_case_no_official_kind() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut offenders = Vec::new();
        for sources in KIND_AGNOSTIC_SOURCES {
            for file in rust_files(&root.join(sources)) {
                let text = std::fs::read_to_string(&file).unwrap();
                if let Some(why) = unreadable(&text) {
                    // A literal, comment or attribute that never closes hides
                    // the rest of the file from every line-based reading.
                    offenders.push(format!("{}: {why}", file.display()));
                    continue;
                }
                for found in special_cases(&text) {
                    offenders.push(format!("{}:{found}", file.display()));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "a kind is meaningful only to the plugin that owns it; the scene envelope, the \
             plugin contract and the engine must not name one:\n{}",
            offenders.join("\n")
        );
    }

    #[test]
    fn test_only_items_come_last_in_the_kind_agnostic_crates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut offenders = Vec::new();
        for sources in KIND_AGNOSTIC_SOURCES {
            for file in rust_files(&root.join(sources)) {
                let text = std::fs::read_to_string(&file).unwrap();
                if let Some(why) = unreadable(&text) {
                    offenders.push(format!("{}: {why}", file.display()));
                    continue;
                }
                for found in production_after_tests(&text) {
                    offenders.push(format!("{}:{found}", file.display()));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "a production item after a `#[cfg(test)]` item hides everything that follows it \
             from the kind guard; keep test-only items last:\n{}",
            offenders.join("\n")
        );
    }

    fn span(item: &Item<'_>) -> (usize, usize) {
        (
            item.lines.first().map_or(0, |(number, _)| *number),
            item.lines.last().map_or(0, |(number, _)| *number),
        )
    }

    #[test]
    fn the_parser_sees_items_the_way_rustfmt_writes_them() {
        // Known positive: the real registry file has its production items
        // one after another and its two test-only items at the end.
        let text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/midori-plugin/src/plugin.rs"),
        )
        .unwrap();
        let items = top_level_items(&text);
        assert_eq!(
            items.iter().filter(|item| item.test_only).count(),
            2,
            "test_support and tests"
        );
        let headers: Vec<&str> = items
            .iter()
            .map(|item| item.lines.first().map_or("", |(_, line)| line.trim_start()))
            .collect();
        assert!(
            headers
                .iter()
                .any(|line| line.starts_with("pub trait ScenePlugin")),
            "{headers:?}"
        );
        assert!(
            headers
                .iter()
                .any(|line| line.starts_with("impl PluginRegistry")),
            "{headers:?}"
        );
        assert!(
            headers
                .iter()
                .any(|line| line.starts_with("pub(crate) mod test_support")),
            "{headers:?}"
        );
        // A long signature is one item, its `) -> … {` line included.
        let items = top_level_items(
            "pub fn f(\n    a: A,\n) -> B\nwhere\n    A: C,\n{\n    B\n}\n\npub struct S;\n",
        );
        assert_eq!(items.len(), 2);
        // Lines 1 to 8 — the closing `}` belongs to the function, the blank
        // line after it to nobody; `pub struct S;` is line 10.
        assert_eq!(span(&items[0]), (1, 8));
        assert_eq!(span(&items[1]), (10, 10));
        // Every item begins at column 0 with a word that says so.
        assert!(
            headers
                .iter()
                .all(|line| !line.starts_with([')', '}', '{'])),
            "{headers:?}"
        );
        assert!(ends_in_code(&text));
    }

    #[test]
    fn the_scanner_knows_what_is_code_and_what_is_text() {
        // Every way a line can start at column 0 without starting an item.
        let text = concat!(
            "pub const A: &str = r##\"\n",          // 1  a raw string opens
            "schema = 1\n",                         // 2  …its content is not indented
            "kind = \"ui.node\"\n",                 // 3
            "\"##;\n",                              // 4  …and closes here
            "\n",                                   // 5
            "    fn f() {\n",                       // 6
            "        let continued = \"first \\\n", // 7  an ordinary string continues
            "[[not.an.item]]\n",                    // 8
            "\";\n",                                // 9  …and ends here
            // 10: a `//` inside a string is not a comment; one after the code is.
            "        let url = \"http://x\"; g(\"ui.text\"); // \"shape.rect\" in a comment\n",
            "        /* a block\n",  // 11 a block comment opens
            "comment at column 0\n", // 12 …runs over a column-0 line
            "        */\n",          // 13 …and closes
            // 14: a character literal is not a lifetime, and a lifetime is not
            // a character literal.
            "        let quote = '\"'; let lifetime: &'static str = \"'a is not a char\";\n",
            "    }\n",                         // 15
            "}\n",                             // 16 the item's closing brace
            "\n",                              // 17
            "#[cfg(test)]\n",                  // 18
            "mod tests {\n",                   // 19
            "        const T: &str = \"a\\\n", // 20 a continuation inside the tests
            "b\";\n",                          // 21
            "        fn t() {}\n",             // 22
            "}\n",                             // 23
        );
        let items = top_level_items(text);
        assert_eq!(items.len(), 2, "the constant with its text, then the tests");
        assert!(!items[0].test_only);
        assert!(items[1].test_only);
        // The closing `}` is the item's last line; the blank line after it is nobody's.
        assert_eq!(span(&items[0]), (1, 16));
        assert_eq!(span(&items[1]), (19, 23));

        // The guard reads shipped literals and ignores comments.
        assert_eq!(
            special_cases(text),
            [
                "3: kind = \"ui.node\"",
                "10: let url = \"http://x\"; g(\"ui.text\");",
            ]
        );
        assert!(production_after_tests(text).is_empty());
        assert!(ends_in_code(text));
    }

    #[test]
    fn the_kind_guard_reads_items_not_a_split_point() {
        // It has teeth…
        assert_eq!(
            special_cases("fn is_text(kind: &str) -> bool {\n    kind == \"ui.text\"\n}\n"),
            ["2: kind == \"ui.text\""]
        );
        assert_eq!(
            special_cases(
                "fn pick(kind: &str) {\n    match kind {\n        \"shape.rect\" => {}\n        _ => {}\n    }\n}\n"
            )
            .len(),
            1
        );
        // …and nothing hides behind an early `#[cfg(test)]`: what follows such
        // an item is production code unless it is marked test-only itself.
        let hidden = "#[cfg(test)]\nfn probe() {}\n\npub fn is_text(kind: &str) -> bool {\n    kind == \"ui.text\"\n}\n";
        assert_eq!(special_cases(hidden), ["5: kind == \"ui.text\""]);
        assert_eq!(
            production_after_tests(hidden),
            ["4: pub fn is_text(kind: &str) -> bool {"]
        );
        // A test-only item followed by another test-only item is the layout
        // every file here has.
        let tests_last = "pub fn f() {}\n\n#[cfg(test)]\nmod test_support {\n    fn a() {}\n}\n\n#[cfg(test)]\nmod tests {\n    fn b() {}\n}\n";
        assert!(special_cases(tests_last).is_empty());
        assert!(production_after_tests(tests_last).is_empty());
        // …and no false positives: prose, comments, split strings and test
        // modules are all invisible to it.
        assert!(special_cases("/// such as `ui.node`\n").is_empty());
        assert!(special_cases("// \"shape.rect\" in a comment\n").is_empty());
        assert!(special_cases(
            "pub fn f() {\n    let ns = \"ui\";\n    let name = \"node\";\n    let shown = format!(\"{ns}.{name}\");\n}\n"
        )
        .is_empty());
        let in_tests = "pub fn f() {}\n\n#[cfg(test)]\nmod tests {\n    fn t() {\n        assert_eq!(\"shape.rect\", \"ui.text\");\n    }\n}\n";
        assert!(special_cases(in_tests).is_empty());
        assert!(production_after_tests(in_tests).is_empty());
    }

    #[test]
    fn only_a_condition_that_needs_test_makes_an_item_test_only() {
        // Read as "can this hold with `test` off?": an item is test-only only
        // when the answer is no.
        for attribute in [
            "#[cfg(test)]",
            "#[cfg(all(test, feature = \"x\"))]",
            "#[cfg(all(feature = \"x\", test))]",
            "#[cfg(all(test, not(feature = \"x\")))]",
            "#[cfg(all(not(any(unix, windows)), test))]",
            "#[cfg( test )]",
            "#[cfg(all(test,))]",
            "#[cfg(all(\n    test,\n    feature = \"x\",\n))]",
            // The same condition, written across lines.
            "#[cfg(\n    all(\n        test,\n        feature = \"x\",\n    )\n)]",
        ] {
            assert!(is_test_only_attribute(attribute), "{attribute}");
        }
        for attribute in [
            // Build configs that happen to mention test.
            "#[cfg(not(test))]",
            "#[cfg(any(test, feature = \"fuzz\"))]",
            "#[cfg(feature = \"test-helpers\")]",
            "#[cfg(debug_assertions)]",
            "#[cfg(not(unix))]",
            "#[cfg(any())]",
            // Not a `cfg` at all, or not one that can be read.
            "#[cfg_attr(test, derive(Debug))]",
            "#[allow(dead_code)]",
            "#[cfg(test]",
            "#[cfg()]",
            "#[cfg(test) or feature = \"x\"]",
            "",
        ] {
            assert!(!is_test_only_attribute(attribute), "{attribute}");
        }
        // What that means for the guard: a negation or a disjunction leaves
        // the item production code, and it is scanned.
        let not_test =
            "#[cfg(not(test))]\npub fn is_text(kind: &str) -> bool {\n    kind == \"ui.text\"\n}\n";
        assert_eq!(special_cases(not_test), ["3: kind == \"ui.text\""]);
        let or_feature = "#[cfg(any(test, feature = \"fuzz\"))]\nmod helpers {\n    pub const KIND: &str = \"shape.rect\";\n}\n";
        assert_eq!(
            special_cases(or_feature),
            ["3: pub const KIND: &str = \"shape.rect\";"]
        );
        // An attribute `cfg`-shaped but unreadable is production code too.
        let unreadable = "#[cfg(test) or feature = \"x\"]\nfn probe() {}\n\npub fn is_text(kind: &str) -> bool {\n    kind == \"ui.text\"\n}\n";
        assert_eq!(special_cases(unreadable), ["5: kind == \"ui.text\""]);
    }

    #[test]
    fn comments_cannot_hide_code_however_they_are_written() {
        // A block comment that closes on the same line, then code.
        let inline = "/* see http://x */ pub fn is_text() -> &'static str {\n    \"ui.text\"\n}\n";
        assert_eq!(special_cases(inline), ["2: \"ui.text\""]);
        // Block comments nest: the outer one is still open after the inner
        // one closes.
        let nested = "/* outer /* inner */ still a comment */ pub fn is_text() -> &'static str { \"ui.text\" }\n";
        // What the guard reports is the line with the comment struck out.
        assert_eq!(
            special_cases(nested),
            ["1: pub fn is_text() -> &'static str { \"ui.text\" }"]
        );
        let nested_lines = "/* outer\n/* inner */ still the outer comment\n*/\npub fn is_text() -> &'static str {\n    \"ui.text\"\n}\n";
        assert_eq!(special_cases(nested_lines), ["5: \"ui.text\""]);
        // A comment that never closes hides the tail from any line-based
        // reading; the guards say so instead of staying silent.
        let unterminated =
            "pub fn f() {}\n\n/* never closed\npub fn is_text() -> &'static str { \"ui.text\" }\n";
        assert!(!ends_in_code(unterminated));
        assert!(!ends_in_code("pub const A: &str = r#\"open\nfn g() {}\n"));
        // …which is why the guards refuse such a file. This is the wiring,
        // not the test above: a guard that forgot to ask would stay silent.
        assert_eq!(unreadable(unterminated), Some(Unreadable::Literal));
        assert_eq!(
            unreadable("pub const A: &str = r#\"open\nfn g() {}\n"),
            Some(Unreadable::Literal)
        );
        assert_eq!(
            unreadable("pub fn g() { \"a\nfn h() {}\n"),
            Some(Unreadable::Literal)
        );
        assert_eq!(unreadable("pub fn f() {}\n"), None);
        assert!(
            special_cases(unterminated).is_empty(),
            "the tail is hidden…"
        );
        // …which is why the guard on real files refuses such a file.
        let mut offenders = Vec::new();
        if !ends_in_code(unterminated) {
            offenders.push("the file ends inside a literal or a comment".to_owned());
        }
        assert_eq!(offenders, ["the file ends inside a literal or a comment"]);
    }

    #[test]
    fn an_attribute_hides_nothing_that_follows_it() {
        // An attribute that never closes would swallow the rest of the file;
        // the file is refused instead.
        let never_closes = "#[cfg(test)]\nmod tests {}\n\n#[cfg(any(unix, test]\npub fn is_text() -> &'static str {\n    \"ui.text\"\n}\n";
        assert_eq!(unreadable(never_closes), Some(Unreadable::Attribute));
        assert!(
            special_cases(never_closes).is_empty(),
            "…so the guard says so, it does not scan on"
        );
        assert_eq!(
            unreadable("pub fn f() {}\n\n#[derive(\n    Debug,\n)\n"),
            Some(Unreadable::Attribute)
        );

        // Code written after an attribute's closing bracket is code, and
        // the attribute applies to it and to nothing else.
        let after_bracket = "#[cfg(test)]\nmod tests {}\n\n#[allow(\n    dead_code,\n)] pub fn later() -> &'static str { \"ui.text\" }\n";
        assert_eq!(unreadable(after_bracket), None);
        // The guard reports the line as it stands, closing bracket included.
        let reported = "6: )] pub fn later() -> &'static str { \"ui.text\" }";
        assert_eq!(special_cases(after_bracket), [reported]);
        assert_eq!(production_after_tests(after_bracket), [reported]);
        let applies_to_it = "#[cfg(\n    test\n)] pub fn helper() -> &'static str { \"ui.text\" }\n\npub fn f() {}\n";
        assert!(
            special_cases(applies_to_it).is_empty(),
            "{:?}",
            special_cases(applies_to_it)
        );

        // An attribute and its item on one line: the attribute applies to
        // that item and to nothing else.
        let own_item = "pub fn f() {}\n\n#[cfg(test)] pub fn helper() -> &'static str { \"ui.text\" }\n\npub fn later() -> &'static str { \"ui.text\" }\n";
        assert_eq!(
            special_cases(own_item),
            ["5: pub fn later() -> &'static str { \"ui.text\" }"]
        );
        // …and the rule that test-only items come last does not care on which
        // line the attribute was written.
        assert_eq!(
            production_after_tests(own_item),
            ["5: pub fn later() -> &'static str { \"ui.text\" }"]
        );
        // Whatever that attribute says is read the same way on one line.
        let negated =
            "pub fn f() {}\n\n#[cfg(not(test))] pub fn helper() -> &'static str { \"ui.text\" }\n";
        assert_eq!(
            special_cases(negated),
            ["3: #[cfg(not(test))] pub fn helper() -> &'static str { \"ui.text\" }"]
        );
        let two_attributes = "#[cfg(test)] #[allow(dead_code)]\npub fn helper() -> &'static str {\n    \"ui.text\"\n}\n\n#[cfg(test)] #[allow(dead_code)] pub fn also() -> &'static str { \"ui.text\" }\n";
        assert!(
            special_cases(two_attributes).is_empty(),
            "{:?}",
            special_cases(two_attributes)
        );

        // Code at column 0 that is nobody's continuation is an item of its
        // own, and production code: it cannot hide behind a test-only item.
        let stray = "#[cfg(test)]\nmod tests {}\n\nmystery \"ui.text\"\npub fn later() {}\n";
        assert_eq!(special_cases(stray), ["4: mystery \"ui.text\""]);
        // …and both it and the item after it are production code after tests.
        assert_eq!(
            production_after_tests(stray),
            ["4: mystery \"ui.text\"", "5: pub fn later() {}"]
        );
        // …while a real continuation is left alone.
        let continued = "pub fn f(\n    x: u8,\n) -> u8\nwhere\n    u8: Copy,\n{\n    x\n}\n";
        assert_eq!(top_level_items(continued).len(), 1);
        assert!(production_after_tests(continued).is_empty());
    }

    #[test]
    fn a_file_whose_brackets_do_not_balance_is_refused() {
        // A continuation line with nothing to continue would take every item
        // after it out of sight; such a file does not compile, and the guards
        // say so rather than vouch for what they could read of it.
        for text in [
            "pub fn f() {\n",
            "}\n",
            "pub fn f() {}\n}\n",
            // A closing brace with nothing to close.
            "pub fn f() }\n",
            "#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n}\npub fn is_text() -> &'static str { \"ui.text\" }\n",
            "pub fn f() {\n    let a = [1, 2;\n",
        ] {
            assert_eq!(unreadable(text), Some(Unreadable::Unbalanced), "{text:?}");
        }
        // Brackets inside literals and comments are text, not structure.
        for text in [
            "pub fn f() {}\nimpl X {\n    fn a() {}\n}\n",
            "pub const S: &str = \"{\";\npub fn h() {}\n",
            "pub fn c() {\n    let x = '{';\n    let y = '}';\n}\n",
            "pub const R: &str = r#\"}\"#;\npub fn h() {}\n",
            "// } not a bracket\npub fn h() {}\n/* { */\n",
            "pub fn g<'a>(x: &'a str) -> Option<&'a str> {\n    Some(x)\n}\n",
        ] {
            assert_eq!(unreadable(text), None, "{text:?}");
        }
        // And the guards on the real files still vouch for them.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for sources in KIND_AGNOSTIC_SOURCES {
            for file in rust_files(&root.join(sources)) {
                assert_eq!(
                    unreadable(&std::fs::read_to_string(&file).unwrap()),
                    None,
                    "{}",
                    file.display()
                );
            }
        }
    }

    #[test]
    fn a_raw_string_closing_at_the_end_of_its_line_is_closed() {
        // The commonest way a multi-line raw string ends: `)"#` alone on a
        // line. Found on real code — a published crate's test file — by
        // running the guards over every source file of ten Bevy crates.
        let bevy_like = "pub fn f() {\n    assert_eq!(\n        shown,\n        r#\"(\n    key: \"value\",\n)\"#\n    );\n}\n\npub fn g() -> &'static str {\n    \"ui.text\"\n}\n";
        assert_eq!(unreadable(bevy_like), None);
        assert_eq!(top_level_items(bevy_like).len(), 2);
        assert_eq!(special_cases(bevy_like), ["11: \"ui.text\""]);
        // Opened and closed on one line, at the line's very end.
        assert!(ends_in_code("pub const A: &str = r#\"\"#\n"));
        assert!(ends_in_code("pub const B: &str = r##\"x\"##\n"));
        // A raw string that really never closes is still refused.
        assert_eq!(
            unreadable("pub const A: &str = r#\"open\nfn g() {}\n"),
            Some(Unreadable::Literal)
        );
    }

    #[test]
    fn an_item_written_after_a_closing_bracket_on_the_same_line_is_read() {
        // The brace closes the item above; what follows it is an item of its
        // own, and not part of a test-only one just because it shares a line.
        let same_line = "#[cfg(test)]\nmod tests {\n    fn t() {}\n} pub fn is_text() -> &'static str { \"ui.text\" }\n";
        assert_eq!(unreadable(same_line), None);
        assert_eq!(
            special_cases(same_line),
            ["4: } pub fn is_text() -> &'static str { \"ui.text\" }"]
        );
        assert_eq!(
            production_after_tests(same_line),
            ["4: } pub fn is_text() -> &'static str { \"ui.text\" }"]
        );
        // With attributes of its own, read like any other item.
        let attributed = "pub struct S {\n    x: u8,\n} #[allow(dead_code)] #[cfg(not(test))] pub fn is_text() -> &'static str {\n    \"ui.text\"\n}\n";
        assert_eq!(unreadable(attributed), None);
        assert_eq!(special_cases(attributed), ["4: \"ui.text\""]);
        assert_eq!(
            top_level_items(attributed).len(),
            2,
            "{:?}",
            top_level_items(attributed)
                .iter()
                .map(|item| item.lines.first().map(|(number, _)| *number))
                .collect::<Vec<_>>()
        );
        // A bracket that closes and nothing more is still the end of the item
        // above, and the tails rustfmt puts at column 0 stay with their item.
        let tails = "pub fn f(\n    x: u8,\n) -> u8\nwhere\n    u8: Copy,\n{\n    let boxed: Box<u8> = Box::new(\n        x,\n    );\n    boxed\n}\npub type A = Vec<\n    u8,\n>;\n\npub fn is_text() -> &'static str {\n    \"ui.text\"\n}\n";
        let items = top_level_items(tails);
        assert_eq!(
            items
                .iter()
                .map(|item| item.lines.first().map_or(0, |(number, _)| *number))
                .collect::<Vec<_>>(),
            [1, 12, 16],
            "three items: the function, the type, the function"
        );
        assert_eq!(special_cases(tails), ["17: \"ui.text\""]);
        assert!(production_after_tests(tails).is_empty());
        // The word alone is a clause; a word that merely begins with it is not.
        assert!(is_where_clause("where"));
        assert!(is_where_clause("  where    T: B,"));
        assert!(!is_where_clause("wherever()"));
        assert!(!is_where_clause("w"));
    }

    #[test]
    fn every_rust_file_in_the_repository_is_readable() {
        // Known positives, and all of them: the guards refuse a file they
        // cannot read to the end, which is only sound if what compiles is
        // always readable. Every source file of this repository is both.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for dir in ["src", "packages"] {
            files.extend(rust_files(&root.join(dir)));
        }
        files.sort();
        let mut refused = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            if let Some(why) = unreadable(&text) {
                refused.push(format!("{}: {why}", file.display()));
            }
        }
        // Seventeen at the time of writing; only growth is fine.
        assert!(
            files.len() >= 17,
            "the corpus is the whole repository: {}",
            files.len()
        );
        assert!(refused.is_empty(), "{}", refused.join("\n"));
    }

    #[test]
    fn official_plugins_depend_on_the_contract_and_nothing_in_the_engine() {
        let packages = Path::new(env!("CARGO_MANIFEST_DIR")).join("packages");
        // A plugin is a package that carries an akivili manifest — the other
        // packages (engine, CLI, scene envelope) are not plugins.
        let mut found: Vec<PathBuf> = std::fs::read_dir(&packages)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir() && path.join("akivili.plugin.toml").exists())
            .collect();
        found.sort();
        // A new plugin is a decision; the count is what makes one visible here.
        assert_eq!(found.len(), 8, "official plugins: {found:?}");

        for plugin in &found {
            let text = std::fs::read_to_string(plugin.join("Cargo.toml")).unwrap();
            let sections = dependency_sections(&text)
                .unwrap_or_else(|error| panic!("{}: {error}", plugin.display()));
            let plain = sections
                .iter()
                .find(|section| section.header == "[dependencies]")
                .map(|section| section.crates.as_slice())
                .unwrap_or_default();
            assert!(
                plain.contains(&"midori-plugin".to_owned()),
                "{} does not depend on the plugin contract",
                plugin.display()
            );
            for section in &sections {
                if !section.shipped {
                    continue;
                }
                for name in &section.crates {
                    assert!(
                        PLUGIN_DEPENDENCIES.contains(&name.as_str()),
                        "{} declares `{name}` in {}: a plugin may use the contract and Bevy, \
                         never the engine, the CLI, another plugin or the scene crate",
                        plugin.display(),
                        section.header
                    );
                }
            }
        }
    }

    /// The crates the guard would hold a plugin to, from the text of a
    /// manifest: everything in the sections that are part of what the plugin
    /// is.
    fn held(text: &str) -> Vec<String> {
        let mut names: Vec<String> = sections(text)
            .into_iter()
            .filter(|(_, shipped, _)| *shipped)
            .flat_map(|(_, _, crates)| crates)
            .collect();
        names.sort();
        names
    }

    /// `(header, shipped, crates)` for every dependency section of a
    /// manifest that reads.
    fn sections(text: &str) -> Vec<(String, bool, Vec<String>)> {
        dependency_sections(text)
            .unwrap_or_else(|error| panic!("not a manifest: {error}"))
            .into_iter()
            .map(|section| (section.header, section.shipped, section.crates))
            .collect()
    }

    #[test]
    fn a_dependency_is_seen_in_every_form_a_manifest_can_write_it() {
        // Plain, with a platform, and with a trailing comment.
        assert_eq!(
            held(
                "[dependencies]\nmidori-plugin = { workspace = true } # the contract\n[target.'cfg(unix)'.dependencies]\nserde = \"1\"\n"
            ),
            ["midori-plugin", "serde"]
        );
        // Every other way TOML has of writing one: the table form of a
        // single entry, a quoted name with a dot in it, a platform's own
        // table, an inline table, a dotted key — the platform's name quoted
        // or not, the header padded or quoted.
        for (text, expected) in [
            (
                "[dependencies.midori-scene]\nversion = \"0.1\"\n",
                vec!["midori-scene"],
            ),
            (
                "[dependencies.\"midori-scene\"]\nversion = \"0.1\"\n",
                vec!["midori-scene"],
            ),
            ("[dependencies.\"a.b\"]\nversion = \"0.1\"\n", vec!["a.b"]),
            (
                "[target.'cfg(unix)'.dependencies.serde]\nversion = \"1\"\n",
                vec!["serde"],
            ),
            (
                "[target.x86_64-unknown-linux-gnu.dependencies.\"q\"]\nversion = \"0.1\"\n",
                vec!["q"],
            ),
            (
                "dependencies = { midori-scene = \"0.1\", bevy = \"0.20\" }\n",
                vec!["bevy", "midori-scene"],
            ),
            (
                "dependencies.midori-scene = \"0.1\"\n",
                vec!["midori-scene"],
            ),
            (
                "target.'cfg(unix)'.dependencies.serde = \"1\"\n",
                vec!["serde"],
            ),
            (
                "[ dependencies ]\n\"bevy\" = { workspace = true }\n",
                vec!["bevy"],
            ),
            (
                "[\"dependencies\"]\nmidori-scene = \"0.1\"\n",
                vec!["midori-scene"],
            ),
            (
                "[ 'dependencies' ]\nmidori-scene = \"0.1\"\n",
                vec!["midori-scene"],
            ),
            (
                "[target.'cfg(unix)'.\"dependencies\"]\nmidori-scene = \"0.1\"\n",
                vec!["midori-scene"],
            ),
        ] {
            assert_eq!(held(text), expected, "{text:?}");
        }
        // A renamed dependency is the crate it renames.
        for text in [
            "[dependencies]\nscene = { package = \"midori-scene\", workspace = true }\n",
            "[dependencies]\nscene = { workspace = true, package = \"midori-scene\" }\n",
            "[dependencies]\nscene = { version = \"0.1\", package = \"midori-scene\" }\n",
        ] {
            assert_eq!(held(text), ["midori-scene"], "{text}");
        }
        // A key called `package` is a crate, not a renaming…
        assert_eq!(held("[dependencies]\npackage = \"1\"\n"), ["package"]);
        // …and so is a crate whose name merely contains the word.
        assert_eq!(
            held("[dependencies]\npackages = { package = \"other\", version = \"1\" }\n"),
            ["other"]
        );
        // Nothing else counts: what the tests, the build script, the
        // workspace's own tables or a patch mention is not part of what the
        // plugin is.
        assert!(
            held(
                "[package]\nname = \"x\"\n\
             [workspace.dependencies]\nmidori-scene = \"0.1\"\n\
             [patch.crates-io]\nmidori-scene = { path = \"../scene\" }\n\
             [dev-dependencies]\nmidori-engine = { workspace = true }\n\
             [build-dependencies]\nmidori = { workspace = true }\n\
             [target.'cfg(unix)'.dev-dependencies]\nmidori-scene = { workspace = true }\n\
             [target.'cfg(unix)'.build-dependencies.midori-scene]\n\
             [dev-dependencies.midori-scene]\n"
            )
            .is_empty()
        );
        // A crate named `target` is a crate, and a target table that holds no
        // dependency table contributes nothing.
        assert_eq!(
            held("[dependencies]\ntarget = \"0.1\"\n[target]\nkind = \"x\"\n"),
            ["target"]
        );
        // What is not TOML is not a manifest: said, not guessed at.
        let unreadable = dependency_sections("[dependencies\n]").unwrap_err();
        assert!(
            unreadable.starts_with("the manifest is not TOML: "),
            "{unreadable}"
        );
        // A build script's dependencies are a section too — one that says
        // nothing about what the plugin is.
        assert_eq!(
            sections(
                "[build-dependencies]\nfoo = \"1\"\n[target.'cfg(unix)'.build-dependencies]\nbar = \"1\"\n"
            ),
            [
                (
                    "[build-dependencies]".to_owned(),
                    false,
                    vec!["foo".to_owned()]
                ),
                (
                    "[target.cfg(unix).build-dependencies]".to_owned(),
                    false,
                    vec!["bar".to_owned()]
                ),
            ]
        );
        // The sections themselves, named and told apart. Order is the
        // parser's, so both sides are sorted by header first.
        let mut found = sections(
            "[dependencies]\nbevy = { workspace = true }\n[target.'cfg(unix)'.dependencies]\nserde = \"1\"\n[dev-dependencies]\ntoml = \"1\"\n",
        );
        found.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            found,
            [
                ("[dependencies]".to_owned(), true, vec!["bevy".to_owned()]),
                (
                    "[dev-dependencies]".to_owned(),
                    false,
                    vec!["toml".to_owned()]
                ),
                (
                    "[target.cfg(unix).dependencies]".to_owned(),
                    true,
                    vec!["serde".to_owned()]
                ),
            ]
        );
    }
}
