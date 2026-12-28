//! The wire: the protocol adapter the verbs are served over.
//!
//! The verbs say what may change. This says how a change is asked for and
//! answered on a byte stream: one JSON-RPC message per line, which is the
//! stdio transport's framing and works the same over any other line-oriented
//! channel. It does no I/O of its own — a line goes in, the lines to write
//! come out — so every rule here is tested without a process, and the binding
//! that owns the streams stays a few lines long.
//!
//! # Two eras, one server
//!
//! The protocol became stateless in [`PROTOCOL_REVISION`](crate::PROTOCOL_REVISION):
//! there is no handshake, every request carries its version and the client's
//! capabilities in `_meta` (`io.modelcontextprotocol/protocolVersion`,
//! `io.modelcontextprotocol/clientCapabilities`), a server answers
//! `server/discover`, and every result says what it is with `resultType`.
//! The clients that open with `initialize` did not vanish with the handshake,
//! so this server answers both. **A request that carries the per-request
//! `_meta` is served statelessly; an `initialize` request puts the connection
//! on the older, handshake-based semantics for as long as it lasts.** The
//! protocol calls that a dual-era server, and this is its rule for which is
//! which.
//!
//! # What is checked, and what comes back
//!
//! | the line | the answer |
//! |---|---|
//! | not JSON | `-32700`, id null |
//! | JSON but not a message — an array (batches are gone), a null id, no `jsonrpc` | `-32600` |
//! | a modern request without `io.modelcontextprotocol/protocolVersion` or `…/clientCapabilities` | `-32602` |
//! | a modern request for a revision this server does not speak | `-32022`, with the ones it does |
//! | a method there is no such thing as — `ping` included, which the revision removed | `-32601` |
//! | `tools/call` for a tool that does not exist | `-32602` |
//! | a tool that refuses | a *result* with `isError: true`, which is where the protocol puts what a model can fix |
//!
//! A tool's answer is `structuredContent` (the verb's own JSON) and, for
//! clients that read only text, the same JSON as one text block.
//!
//! # Confirmation is the protocol's, not an argument's
//!
//! `object.destroy` needs a person to agree. On the modern semantics that is
//! the protocol's two-pass flow: the first call is answered with
//! `resultType: "input_required"` and an `elicitation/create` request, and the
//! client retries the same call with the person's answer in `inputResponses`.
//! On the older semantics the server asks the client directly, with a
//! request of its own, and finishes the call when the answer comes back.
//!
//! Whatever the caller wrote under `confirm_token` is dropped before the verb
//! sees it, and the published schema for `object.destroy` has no such field:
//! a string anyone can write is not a person agreeing. The `requestState` that
//! goes out with the question is keyed to the request it was issued for and
//! expires, so an answer given for one object cannot be reused for another,
//! nor after the person has walked away. It is verified before it is trusted:
//! it passes through the client, and the protocol says to treat what passes
//! through the client as the client's.

use std::fmt::Display;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{PROTOCOL_REVISION, SceneState, ToolError, resolve_tool_name, server_info, tools};

type HmacSha256 = Hmac<Sha256>;

/// The handshake-based revisions this server also speaks, newest first.
///
/// From one to the next they differ in what a *client* may put in a request
/// and in what it knows to read out of a result; the methods used here —
/// `initialize`, `ping`, `tools/list`, `tools/call`, `elicitation/create` —
/// have the same shape in all of them, with everything later added being
/// something an older client ignores.
pub const LEGACY_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// How long a confirmation is worth, from the moment it is asked for.
const CONFIRMATION_TTL_SECS: u64 = 300;

/// The key a question is sent under, in `inputRequests` and in the client's
/// `inputResponses`.
const CONFIRM: &str = "confirm";

/// Where a modern request says which revision it speaks.
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";

/// Where a modern request says what the client can do.
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";

/// What a client is told about using this server, where the protocol has a
/// place for it.
const INSTRUCTIONS: &str = "This server edits one scene, object by object, and shows every change in its \
window. Read first: `scene_describe` gives the revision, and every write must pass that revision as \
`expect_revision` — a stale revision is refused and changes nothing. Paint with `object_update`: \
existing config keys, or the axes of a position (an axis you leave out keeps its value). A write \
that would leave the scene with a problem it does not have — a kind no plugin owns, a value a plugin \
refuses, a position that is not finite — is refused and costs no revision; `scene_validate` says \
what is wrong. Removing an object asks the user to confirm. `scene_history` undoes and redoes, one \
revision at a time. A picture: `scene_shot` renders the scene as it stands and answers the PNG's \
digest and its file, the picture itself only when asked with `inline`.";

/// The codes an answer can carry: JSON-RPC 2.0's own, and the one the protocol
/// reserves for a version it does not speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Code {
    /// The line was not JSON.
    ParseError,
    /// The line was JSON but not a message (an array, a null id, no `jsonrpc`).
    InvalidRequest,
    /// There is no such method.
    MethodNotFound,
    /// The method exists and its parameters do not fit — including a request
    /// without the `_meta` its revision requires, and a tool that does not
    /// exist.
    InvalidParams,
    /// The request names a revision of the protocol this server does not
    /// speak.
    UnsupportedProtocolVersion,
}

impl Code {
    /// The number that goes on the wire.
    pub const fn number(self) -> i64 {
        match self {
            Self::ParseError => -32700,
            Self::InvalidRequest => -32600,
            Self::MethodNotFound => -32601,
            Self::InvalidParams => -32602,
            Self::UnsupportedProtocolVersion => -32022,
        }
    }
}

/// One line of the wire, read as far as it can be.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    /// A request: something to do, and an id to answer with.
    Request {
        /// What the answer must carry.
        id: Value,
        /// What is being asked for.
        method: String,
        /// What it is being asked for with.
        params: Map<String, Value>,
    },
    /// A notification: something to note, no answer.
    Notification {
        /// What is being noted.
        method: String,
        /// What it is being noted with.
        params: Map<String, Value>,
    },
    /// The client's answer to a request this server made — the older
    /// semantics' way of asking the user something.
    Response {
        /// The id of the request it answers.
        id: Value,
        /// The client's result, or the error it reported instead.
        answer: Result<Value, Value>,
    },
    /// Not a message: the error to answer with, its id null when none could
    /// be read.
    Reject {
        /// What the error must carry.
        id: Value,
        /// Which error.
        code: Code,
        /// What was wrong with the line.
        message: String,
    },
}

/// Reads one line. It does not check that the message *fits the protocol* —
/// that is the server's, because it depends on which era the connection is
/// on; it checks that there is a message here at all.
pub fn read(line: &str) -> Incoming {
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(error) => {
            return refuse(
                Value::Null,
                Code::ParseError,
                format!("Parse error: {error}"),
            );
        }
    };
    read_value(value)
}

fn refuse(id: Value, code: Code, message: String) -> Incoming {
    Incoming::Reject { id, code, message }
}

fn read_value(value: Value) -> Incoming {
    let Value::Object(fields) = value else {
        return refuse(
            Value::Null,
            Code::InvalidRequest,
            "Invalid Request: a message is one JSON object, on one line (batches are not part of the \
             protocol)"
                .into(),
        );
    };
    let id = match fields.get("id") {
        None => None,
        Some(id @ (Value::Number(_) | Value::String(_))) => Some(id.clone()),
        // An id that is null, or anything but a string or a number, cannot be
        // answered to.
        Some(_) => {
            let (code, message) = match fields.get("id") {
                Some(Value::Null) => (
                    Code::InvalidRequest,
                    "Invalid Request: a request id must not be null",
                ),
                _ => (
                    Code::InvalidRequest,
                    "Invalid Request: `id` must be a string or a number",
                ),
            };
            return refuse(Value::Null, code, message.into());
        }
    };
    if fields.get("jsonrpc") != Some(&Value::String("2.0".into())) {
        return refuse(
            id.unwrap_or(Value::Null),
            Code::InvalidRequest,
            "Invalid Request: `jsonrpc` must be \"2.0\"".into(),
        );
    }
    let params = match fields.get("params") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(params)) => params.clone(),
        Some(_) => {
            return refuse(
                id.unwrap_or(Value::Null),
                Code::InvalidParams,
                "Invalid params: `params` must be an object".into(),
            );
        }
    };
    let method = match fields.get("method") {
        Some(Value::String(method)) => Some(method.clone()),
        Some(_) => {
            return refuse(
                id.unwrap_or(Value::Null),
                Code::InvalidRequest,
                "Invalid Request: `method` must be a string".into(),
            );
        }
        None => None,
    };
    match (method, id) {
        (Some(method), Some(id)) => Incoming::Request { id, method, params },
        (Some(method), None) => Incoming::Notification { method, params },
        (None, Some(id)) => match (fields.get("result"), fields.get("error")) {
            (Some(result), None) => Incoming::Response {
                id,
                answer: Ok(result.clone()),
            },
            (None, Some(error)) => Incoming::Response {
                id,
                answer: Err(error.clone()),
            },
            _ => refuse(
                id,
                Code::InvalidRequest,
                "Invalid Request: a message has a `method`, or exactly one of `result` and \
                 `error`"
                    .into(),
            ),
        },
        (None, None) => refuse(
            Value::Null,
            Code::InvalidRequest,
            "Invalid Request: a message has a `method`".into(),
        ),
    }
}

/// A message as one line: compact JSON, with no newline in it.
///
/// Compact JSON escapes every line break JSON has an escape for, so the one
/// newline that ends the line on the wire is the only `\n` in it. It does
/// **not** escape the Unicode line separators (U+2028, U+2029, U+0085): they
/// are ordinary characters in a JSON string. A reader must therefore split
/// the stream on `\n` and on nothing else — anything that breaks lines the
/// way text does (`str.splitlines`, and the like) will cut a message in two.
pub fn line(message: &Value) -> String {
    serde_json::to_string(message).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"Internal error"}}"#
            .to_owned()
    })
}

/// What the server does with one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Lines to write, each one whole message, in this order.
    Lines(Vec<String>),
    /// Nothing to write: a notification, an answer to something else, or a
    /// question that is now waiting for the user.
    Quiet,
}

/// Which semantics a request is served with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Manner {
    /// The stateless revision.
    modern: bool,
    /// The client said it can put a question to the user.
    elicitation: bool,
}

/// A server for one connection.
///
/// It holds what has to be remembered across lines — which era the connection
/// is on, a question the user has not answered yet, the key confirmations are
/// signed with — and nothing about the scene: that is passed in with every
/// line, so the scene can be shown by someone else while it is being edited.
pub struct Server {
    /// Whether the connection opened with a handshake.
    legacy: bool,
    /// Whether a handshaken client said it can be asked to put a question to
    /// the user. (On the modern semantics that is said per request, in
    /// `_meta`, and read per request.)
    legacy_elicitation: bool,
    confirmations: Confirmations,
    pending: Option<Pending>,
    questions: u64,
    now: Box<dyn Fn() -> u64 + Send + Sync>,
}

/// A question put to the user on the older semantics, waiting for its answer.
struct Pending {
    /// The id of this server's request to the client.
    question: Value,
    /// The id of the client's call it will finish.
    request: Value,
    /// The verb being called.
    name: String,
    /// What it was called with, the confirmation left out.
    arguments: Value,
}

impl Server {
    /// A server for a connection that has not said which era it is on.
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            legacy: false,
            legacy_elicitation: false,
            confirmations: Confirmations::fresh()?,
            pending: None,
            questions: 0,
            now: Box::new(system_seconds),
        })
    }

    /// Reads the clock from `now` — seconds since the Unix epoch — instead of
    /// the system's.
    pub fn with_clock(mut self, now: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.now = Box::new(now);
        self
    }

    /// Handles one line of the wire, editing `state` as the line asks.
    pub fn handle(&mut self, state: &mut SceneState, text: &str) -> Outcome {
        match read(text) {
            Incoming::Reject { id, code, message } => {
                Outcome::Lines(vec![line(&error(id, code, message, None))])
            }
            Incoming::Notification { method, params } => self.on_notification(method, params),
            Incoming::Response { id, answer } => self.on_response(state, id, answer),
            Incoming::Request { id, method, params } => {
                Outcome::Lines(self.on_request(state, id, method, Value::Object(params)))
            }
        }
    }

    fn on_notification(&mut self, method: String, params: Map<String, Value>) -> Outcome {
        // A call cancelled while its question is out has nothing left to
        // finish. (On the modern semantics the question travels in the
        // answer, so there is nothing here to drop.)
        if method == "notifications/cancelled"
            && let Some(pending) = &self.pending
            && params.get("requestId") == Some(&pending.request)
        {
            self.pending = None;
        }
        Outcome::Quiet
    }

    fn on_response(
        &mut self,
        state: &mut SceneState,
        id: Value,
        answer: Result<Value, Value>,
    ) -> Outcome {
        let Some(pending) = self.pending.take() else {
            return Outcome::Quiet;
        };
        if id != pending.question {
            // An answer to something this server never asked.
            self.pending = Some(pending);
            return Outcome::Quiet;
        }
        let manner = self.manner_for(None);
        let settled = match answer {
            Ok(result) => match accepted(&result) {
                Some(true) => self.run(
                    state,
                    pending.request,
                    &pending.name,
                    &confirmed(&pending.name, &pending.arguments),
                    manner,
                ),
                Some(false) => tool_error(
                    pending.request,
                    "the user declined: nothing was changed",
                    manner,
                ),
                None => tool_error(
                    pending.request,
                    "the answer did not say yes or no: nothing was changed",
                    manner,
                ),
            },
            Err(reported) => tool_error(
                pending.request,
                format!(
                    "the question could not be put to the user ({}): nothing was changed",
                    reported
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("the client reported an error")
                ),
                manner,
            ),
        };
        Outcome::Lines(vec![line(&settled)])
    }

    fn on_request(
        &mut self,
        state: &mut SceneState,
        id: Value,
        method: String,
        params: Value,
    ) -> Vec<String> {
        if method == "initialize" {
            return vec![line(&self.initialize(id, &params))];
        }
        let manner = self.manner_for(Some(&params));
        if manner.modern
            && let Some((code, message, data)) = modern_meta_problem(&params)
        {
            return vec![line(&error(id, code, message, data))];
        }
        match method.as_str() {
            "server/discover" if manner.modern => vec![line(&result(id, discover(), true))],
            "tools/list" => {
                let mut found = Map::new();
                found.insert("tools".into(), Value::Array(tool_list()));
                if manner.modern {
                    // Cacheable, and the same for every caller: the list does
                    // not change while the process lives.
                    found.insert("ttlMs".into(), json!(3_600_000));
                    found.insert("cacheScope".into(), json!("public"));
                }
                vec![line(&result(id, found, manner.modern))]
            }
            "tools/call" => self.call_tool(state, id, &params, manner),
            "ping" if !manner.modern => vec![line(&result(id, Map::new(), false))],
            other => vec![line(&error(
                id,
                Code::MethodNotFound,
                format!("Method not found: {other}"),
                None,
            ))],
        }
    }

    /// The semantics this request is served with: the connection's era, and —
    /// on the modern one — what this request's `_meta` says the client can do.
    fn manner_for(&self, params: Option<&Value>) -> Manner {
        if self.legacy {
            return Manner {
                modern: false,
                elicitation: self.legacy_elicitation,
            };
        }
        Manner {
            modern: true,
            elicitation: params.is_some_and(may_elicit),
        }
    }

    /// The handshake of the older semantics: it answers, and puts the
    /// connection on those semantics from here on.
    fn initialize(&mut self, id: Value, params: &Value) -> Value {
        let Some(Value::String(requested)) = params.get("protocolVersion") else {
            return error(
                id,
                Code::InvalidParams,
                "Invalid params: `initialize` names its `protocolVersion`".into(),
                None,
            );
        };
        // The version asked for, when it is one of these; otherwise the newest
        // of these, which is what the older semantics tell a server to answer.
        let answered = LEGACY_VERSIONS
            .iter()
            .find(|known| **known == requested.as_str())
            .unwrap_or(&LEGACY_VERSIONS[0]);
        self.legacy = true;
        self.legacy_elicitation = params
            .pointer("/capabilities/elicitation")
            .is_some_and(Value::is_object);
        let mut answer = Map::new();
        answer.insert("protocolVersion".into(), json!(answered));
        answer.insert("capabilities".into(), json!({ "tools": {} }));
        answer.insert("serverInfo".into(), server_info());
        answer.insert("instructions".into(), json!(INSTRUCTIONS));
        result(id, answer, false)
    }

    fn call_tool(
        &mut self,
        state: &mut SceneState,
        id: Value,
        params: &Value,
        manner: Manner,
    ) -> Vec<String> {
        let Some(Value::String(name)) = params.get("name") else {
            return vec![line(&error(
                id,
                Code::InvalidParams,
                "Invalid params: `tools/call` names a tool in `name`".into(),
                None,
            ))];
        };
        // The verbs are published under underscore names; a dotted spelling
        // from before the rename is the same tool. Resolve before anything
        // reads the name, so the question, the confirmation and the answer
        // all carry the published spelling. A name that resolves to nothing
        // is refused here, spelled the way the caller wrote it.
        let Some(tool) = resolve_tool_name(name) else {
            return vec![line(&error(
                id,
                Code::InvalidParams,
                format!("Unknown tool: {name}"),
                None,
            ))];
        };
        let name: &str = &tool;
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(value @ Value::Object(_)) => value.clone(),
            Some(_) => {
                return vec![line(&error(
                    id,
                    Code::InvalidParams,
                    "Invalid params: `arguments` must be an object".into(),
                    None,
                ))];
            }
        };
        // Whatever the caller wrote by way of confirming is not a person
        // agreeing; it comes off before the verb can see it.
        let arguments = unconfirmed(name, arguments);
        if manner.modern {
            // The modern semantics carry the answer to a question in a retry
            // of the very call it was about.
            if let Some(responses) = params
                .get("inputResponses")
                .filter(|value| value.is_object())
            {
                return self.retry(
                    state,
                    id,
                    name,
                    &arguments,
                    responses,
                    params.get("requestState"),
                    manner,
                );
            }
            if params.get("requestState").is_some() {
                return vec![line(&tool_error(
                    id,
                    format!(
                        "{name} was not carried out — the retry carried a `requestState` but no \
                         answer to `{CONFIRM}`; nothing was changed"
                    ),
                    manner,
                ))];
            }
        }
        match state.call(name, arguments.clone()) {
            Ok(value) => vec![line(&tool_result(id, &value, manner))],
            Err(ToolError::NeedsConfirmation { what }) => {
                self.ask(id, name, arguments, what, manner)
            }
            Err(refused) => vec![line(&tool_error(id, refused, manner))],
        }
    }

    /// A retry of a call that was answered with a question: it carries the
    /// user's answer, and the confirmation the question was issued with.
    #[allow(clippy::too_many_arguments)]
    fn retry(
        &mut self,
        state: &mut SceneState,
        id: Value,
        name: &str,
        arguments: &Value,
        responses: &Value,
        request_state: Option<&Value>,
        manner: Manner,
    ) -> Vec<String> {
        let checked = match request_state.and_then(Value::as_str) {
            None => Err(
                "the retry carried no `requestState`, so there is nothing to match the answer to"
                    .to_owned(),
            ),
            Some(token) => self
                .confirmations
                .verify(token, name, arguments, (self.now)()),
        };
        let agreed = checked.and_then(|()| match responses.get(CONFIRM).and_then(accepted) {
            Some(true) => Ok(()),
            Some(false) => Err("the user declined".to_owned()),
            None => Err("the answer did not say yes or no".to_owned()),
        });
        match agreed {
            Ok(()) => vec![line(&self.run(
                state,
                id,
                name,
                &confirmed(name, arguments),
                manner,
            ))],
            Err(why) => vec![line(&tool_error(
                id,
                format!(
                    "{name} was not carried out — {why}; nothing was changed. Call it again to ask \
                     the user afresh."
                ),
                manner,
            ))],
        }
    }

    /// Carries out a call the user has agreed to.
    fn run(
        &mut self,
        state: &mut SceneState,
        id: Value,
        name: &str,
        arguments: &Value,
        manner: Manner,
    ) -> Value {
        match state.call(name, arguments.clone()) {
            Ok(value) => tool_result(id, &value, manner),
            // Only a verb that was asked about comes here agreed, so this is
            // not a second question but a verb that changed its mind.
            Err(ToolError::NeedsConfirmation { what }) => tool_error(
                id,
                format!("{what}: the agreement did not take; nothing was changed"),
                manner,
            ),
            Err(refused) => tool_error(id, refused, manner),
        }
    }

    /// Asks the user, the way the connection's semantics ask.
    fn ask(
        &mut self,
        id: Value,
        name: &str,
        arguments: Value,
        what: String,
        manner: Manner,
    ) -> Vec<String> {
        if !manner.elicitation {
            return vec![line(&tool_error(
                id,
                format!(
                    "{what}: that needs the user's agreement, and this client did not say it can ask \
                     (`elicitation`), so nothing was changed"
                ),
                manner,
            ))];
        }
        let message = format!(
            "{what}? This cannot be undone by replaying the document; `scene.history` can still \
             step back to the revision before it."
        );
        if !manner.modern {
            // The older semantics: a request from this server, on the same
            // stream, answered by a line that comes later.
            self.questions += 1;
            let question = Value::String(format!("question-{}", self.questions));
            self.pending = Some(Pending {
                question: question.clone(),
                request: id,
                name: name.to_owned(),
                arguments,
            });
            return vec![line(&json!({
                "jsonrpc": "2.0",
                "id": question,
                "method": "elicitation/create",
                "params": { "message": message, "requestedSchema": yes_or_no() },
            }))];
        }
        let token = self.confirmations.issue(name, &arguments, (self.now)());
        let mut answer = Map::new();
        answer.insert("resultType".into(), json!("input_required"));
        answer.insert(
            "inputRequests".into(),
            json!({
                CONFIRM: {
                    "method": "elicitation/create",
                    "params": { "mode": "form", "message": message, "requestedSchema": yes_or_no() }
                }
            }),
        );
        answer.insert("requestState".into(), Value::String(token));
        answer.insert(
            "_meta".into(),
            json!({ "io.modelcontextprotocol/serverInfo": server_info() }),
        );
        vec![line(
            &json!({ "jsonrpc": "2.0", "id": id, "result": answer }),
        )]
    }
}

fn system_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// What is asked: one yes-or-no.
fn yes_or_no() -> Value {
    json!({
        "type": "object",
        "properties": { "confirm": { "type": "boolean", "title": "Agree" } },
        "required": ["confirm"],
    })
}

/// What is wrong with a modern request's `_meta`, when something is.
fn modern_meta_problem(params: &Value) -> Option<(Code, String, Option<Value>)> {
    let missing = |what: &str| {
        (
            Code::InvalidParams,
            format!(
                "Invalid params: `_meta` lacks `{what}`; every request carries `{VERSION_KEY}` and \
                 `{CAPABILITIES_KEY}` in it"
            ),
            None,
        )
    };
    let Some(Value::Object(meta)) = params.get("_meta") else {
        return Some(missing(VERSION_KEY));
    };
    let Some(Value::String(version)) = meta.get(VERSION_KEY) else {
        return Some(missing(VERSION_KEY));
    };
    if !matches!(meta.get(CAPABILITIES_KEY), Some(Value::Object(_))) {
        return Some(missing(CAPABILITIES_KEY));
    }
    if version != PROTOCOL_REVISION {
        return Some((
            Code::UnsupportedProtocolVersion,
            "Unsupported protocol version".to_owned(),
            Some(json!({ "supported": [PROTOCOL_REVISION], "requested": version })),
        ));
    }
    None
}

/// Whether a modern request's `_meta` says the client can ask the user.
fn may_elicit(params: &Value) -> bool {
    // By key, not by JSON pointer: the key itself holds a `/`, which a
    // pointer would split on.
    params
        .get("_meta")
        .and_then(|meta| meta.get(CAPABILITIES_KEY))
        .and_then(|capabilities| capabilities.get("elicitation"))
        .is_some_and(Value::is_object)
}

/// What the server says when asked what it is.
fn discover() -> Map<String, Value> {
    let mut found = Map::new();
    found.insert("supportedVersions".into(), json!([PROTOCOL_REVISION]));
    found.insert("capabilities".into(), json!({ "tools": {} }));
    found.insert("instructions".into(), json!(INSTRUCTIONS));
    found.insert("ttlMs".into(), json!(3_600_000));
    found.insert("cacheScope".into(), json!("public"));
    found
}

/// The verbs as the protocol lists them.
fn tool_list() -> Vec<Value> {
    tools()
        .into_iter()
        .map(|tool| {
            let mut schema = tool.input_schema;
            let mut description = tool.description;
            if tool.name == "object_destroy" {
                description = "Remove one object, with everything written under it. The user is \
asked to agree first; nothing is removed if they do not."
                    .to_owned();
                description.push_str(" Formerly `object.destroy`.");
                if let Some(Value::Object(properties)) = schema.get_mut("properties") {
                    properties.remove("confirm_token");
                }
            }
            json!({
                "name": tool.name,
                "description": description,
                "inputSchema": schema,
                "outputSchema": { "type": "object" },
                "annotations": serde_json::to_value(tool.annotations).unwrap_or_else(|_| json!({})),
            })
        })
        .collect()
}

/// A result, dressed as the connection's semantics dress one.
fn result(id: Value, mut body: Map<String, Value>, modern: bool) -> Value {
    if modern {
        body.insert("resultType".into(), json!("complete"));
        body.insert(
            "_meta".into(),
            json!({ "io.modelcontextprotocol/serverInfo": server_info() }),
        );
    }
    json!({ "jsonrpc": "2.0", "id": id, "result": body })
}

/// An error answer.
fn error(id: Value, code: Code, message: String, data: Option<Value>) -> Value {
    let mut reported = Map::new();
    reported.insert("code".into(), json!(code.number()));
    reported.insert("message".into(), Value::String(message));
    if let Some(data) = data {
        reported.insert("data".into(), data);
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": reported })
}

/// A tool's answer: what it produced, as structure and as text.
fn tool_result(id: Value, value: &Value, manner: Manner) -> Value {
    let mut body = Map::new();
    body.insert(
        "content".into(),
        json!([{ "type": "text", "text": line(value) }]),
    );
    body.insert("structuredContent".into(), value.clone());
    body.insert("isError".into(), json!(false));
    result(id, body, manner.modern)
}

/// A tool's refusal. The protocol puts what a model can fix in a result, not
/// in an error: a refused write is the model's to retry, not the client's to
/// give up on.
fn tool_error(id: Value, what: impl Display, manner: Manner) -> Value {
    let mut body = Map::new();
    body.insert(
        "content".into(),
        json!([{ "type": "text", "text": what.to_string() }]),
    );
    body.insert("isError".into(), json!(true));
    result(id, body, manner.modern)
}

/// The arguments of a call with any confirmation the caller wrote taken off.
fn unconfirmed(name: &str, mut arguments: Value) -> Value {
    let Value::Object(fields) = &mut arguments else {
        return arguments;
    };
    if name == "object_destroy" {
        fields.remove("confirm_token");
    }
    if name == "scene_transaction"
        && let Some(Value::Array(operations)) = fields.get_mut("ops")
    {
        for operation in operations {
            if operation.get("op").and_then(Value::as_str) == Some("object.destroy")
                && let Some(Value::Object(args)) = operation.get_mut("args")
            {
                args.remove("confirm_token");
            }
        }
    }
    arguments
}

/// The arguments of a call with the confirmation the user gave put back, in
/// the verb's own terms.
fn confirmed(name: &str, arguments: &Value) -> Value {
    let mut arguments = match arguments {
        Value::Object(map) => map.clone(),
        _ => return arguments.clone(),
    };
    let agree = |args: &mut Map<String, Value>| {
        args.insert("confirm_token".into(), json!("confirm"));
    };
    if name == "object_destroy" {
        agree(&mut arguments);
    }
    if let Some(Value::Array(operations)) = arguments.get_mut("ops") {
        for operation in operations {
            if operation.get("op").and_then(Value::as_str) == Some("object.destroy")
                && let Some(Value::Object(args)) = operation.get_mut("args")
            {
                agree(args);
            }
        }
    }
    Value::Object(arguments)
}

/// Whether an answer to the question is a yes, a no, or neither.
fn accepted(answer: &Value) -> Option<bool> {
    if answer.get("action")?.as_str()? != "accept" {
        return Some(false);
    }
    answer.pointer("/content/confirm")?.as_bool()
}

/// Signs confirmations, and checks what comes back.
struct Confirmations {
    key: [u8; 32],
}

impl Confirmations {
    fn fresh() -> Result<Self, String> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|error| {
            format!("the system would not provide randomness to key confirmations: {error}")
        })?;
        Ok(Self { key })
    }

    fn mac(&self, payload: &[u8]) -> Result<HmacSha256, String> {
        let mut mac = HmacSha256::new_from_slice(&self.key)
            .map_err(|error| format!("the confirmation key was refused: {error}"))?;
        mac.update(payload);
        Ok(mac)
    }

    /// A confirmation for calling `name` with `arguments`, good until `now`
    /// has moved past its time.
    fn issue(&self, name: &str, arguments: &Value, now: u64) -> String {
        let payload = format!(
            "{{\"arguments\":\"{}\",\"expires\":{},\"method\":{}}}",
            fingerprint(arguments),
            now + CONFIRMATION_TTL_SECS,
            json!(name)
        );
        // A 32-byte key is never refused; were it to be, the tag would be
        // empty and nothing signed with it would ever verify.
        let tag = self
            .mac(payload.as_bytes())
            .map(|mac| mac.finalize().into_bytes().to_vec())
            .unwrap_or_default();
        format!("{}.{}", hex(payload.as_bytes()), hex(&tag))
    }

    /// Whether `token` is a confirmation, still in time, for calling `name`
    /// with `arguments` — the same request it was issued for, and no other.
    fn verify(&self, token: &str, name: &str, arguments: &Value, now: u64) -> Result<(), String> {
        let not_ours = || "it is not a confirmation this server issued".to_owned();
        let (payload, tag) = token.split_once('.').ok_or_else(not_ours)?;
        let payload = unhex(payload).ok_or_else(not_ours)?;
        let tag = unhex(tag).ok_or_else(not_ours)?;
        self.mac(&payload)?
            .verify_slice(&tag)
            .map_err(|_| "it was altered after it was issued".to_owned())?;
        let claims: Value = serde_json::from_slice(&payload).map_err(|_| not_ours())?;
        if claims["method"] != json!(name) || claims["arguments"] != json!(fingerprint(arguments)) {
            return Err("it was given for a different request".to_owned());
        }
        let expires = claims["expires"].as_u64().ok_or_else(not_ours)?;
        if now > expires {
            return Err("it has expired".to_owned());
        }
        Ok(())
    }
}

/// A request's identity: its arguments with every key in a fixed order,
/// hashed — so the same arguments are the same request however the client
/// writes them out the second time.
fn fingerprint(value: &Value) -> String {
    hex(Sha256::digest(canonical(value).as_bytes()).as_slice())
}

/// JSON with its object keys sorted, at every depth.
fn canonical(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let mut text = String::from("{");
            for (at, key) in keys.iter().enumerate() {
                if at > 0 {
                    text.push(',');
                }
                text.push_str(&json!(key).to_string());
                text.push(':');
                text.push_str(&canonical(&map[*key]));
            }
            text.push('}');
            text
        }
        Value::Array(items) => {
            let mut text = String::from("[");
            for (at, item) in items.iter().enumerate() {
                if at > 0 {
                    text.push(',');
                }
                text.push_str(&canonical(item));
            }
            text.push(']');
            text
        }
        plain => plain.to_string(),
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(DIGITS[usize::from(byte >> 4)] as char);
        text.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    text
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use midori_plugin::SceneDocument;

    use super::*;

    const SCENE: &str = r##"
schema = 1
id = "demo"

[[nodes]]
id = "plate"
kind = "shape.rect"
[nodes.transform]
x = 10.0
y = 0.5
[nodes.config]
size = [100.0, 50.0]
color = "#334155"

[[nodes]]
id = "label"
kind = "ui.text"
[nodes.config]
text = "hello"
color = "#e6edf3"
"##;

    /// Everything a modern request has to carry, with the client able to
    /// have the user asked.
    fn meta() -> Value {
        json!({
            VERSION_KEY: PROTOCOL_REVISION,
            "io.modelcontextprotocol/clientInfo": { "name": "test-client", "version": "0.0.0" },
            CAPABILITIES_KEY: { "elicitation": { "form": {} } },
        })
    }

    /// A modern request, as the protocol's own examples write one.
    fn modern(method: &str, mut params: Value) -> String {
        params["_meta"] = meta();
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string()
    }

    /// A modern request whose client did not say it can ask the user.
    fn modern_mute(method: &str, mut params: Value) -> String {
        params["_meta"] = json!({ VERSION_KEY: PROTOCOL_REVISION, CAPABILITIES_KEY: {} });
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string()
    }

    /// A request of the older semantics: no `_meta`.
    fn older(method: &str, params: Value) -> String {
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string()
    }

    fn call(name: &str, arguments: Value) -> String {
        modern(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    /// A scene opened for editing. Not called `state`, because a test that
    /// binds its own `state` would then shadow it.
    fn fresh() -> SceneState {
        SceneState::new(SceneDocument::parse(SCENE).unwrap())
    }

    fn parsed(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    /// The one line a request is answered with, read back as JSON.
    fn ask(server: &mut Server, state: &mut SceneState, request: &str) -> Value {
        let Outcome::Lines(lines) = server.handle(state, request) else {
            panic!("no answer to {request}");
        };
        assert_eq!(lines.len(), 1, "{request}");
        parsed(&lines[0])
    }

    fn answered(server: &mut Server, state: &mut SceneState, request: &str) -> (Value, Value) {
        let answer = ask(server, state, request);
        assert_eq!(answer["jsonrpc"], "2.0");
        (answer["result"].clone(), answer["error"].clone())
    }

    /// Opens a connection on the older semantics, saying whether the client
    /// can be asked to put a question to the user.
    fn opened(elicitation: bool, version: &str) -> (Server, SceneState) {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let open = json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {
                "protocolVersion": version,
                "capabilities": if elicitation { json!({ "elicitation": { "form": {} } }) } else { json!({}) },
                "clientInfo": { "name": "an older client", "version": "1.0.0" },
            }
        });
        let (result, error) = answered(&mut server, &mut state, &open.to_string());
        assert!(error.is_null(), "{error}");
        assert!(result["protocolVersion"].is_string(), "{result}");
        (server, state)
    }

    /// The user's yes.
    fn yes() -> Value {
        json!({ "action": "accept", "content": { "confirm": true } })
    }

    /// The user's no.
    fn no() -> Value {
        json!({ "action": "decline" })
    }

    #[test]
    fn a_modern_request_without_its_meta_is_malformed() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let bare =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }).to_string();
        let (result, error) = answered(&mut server, &mut state, &bare);
        assert!(result.is_null(), "{result}");
        assert_eq!(error["code"], -32602, "{error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("protocolVersion"),
            "{error}"
        );

        // One required field, then the other.
        let version_only = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/list",
            "params": { "_meta": { VERSION_KEY: PROTOCOL_REVISION } }
        })
        .to_string();
        let (_, error) = answered(&mut server, &mut state, &version_only);
        assert_eq!(error["code"], -32602, "{error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("clientCapabilities"),
            "{error}"
        );
        assert!(state.edits() == 0);
    }

    #[test]
    fn a_modern_request_for_another_revision_is_answered_with_the_ones_this_server_speaks() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let elsewhere = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/list",
            "params": { "_meta": { VERSION_KEY: "1900-01-01", CAPABILITIES_KEY: {} } }
        })
        .to_string();
        let (result, error) = answered(&mut server, &mut state, &elsewhere);
        assert!(result.is_null());
        // The protocol's own shape for this error: the code it reserves for
        // it, and the list a client picks its retry from.
        assert_eq!(
            error,
            json!({
                "code": -32022,
                "message": "Unsupported protocol version",
                "data": { "supported": [PROTOCOL_REVISION], "requested": "1900-01-01" },
            })
        );
    }

    #[test]
    fn discover_names_the_revision_the_capabilities_and_itself() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let (result, error) = answered(
            &mut server,
            &mut state,
            &modern("server/discover", json!({})),
        );
        assert!(error.is_null(), "{error}");
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["supportedVersions"], json!([PROTOCOL_REVISION]));
        assert_eq!(
            result["capabilities"],
            json!({ "tools": {} }),
            "no prompts, no resources: none are offered"
        );
        assert_eq!(
            result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "midori"
        );
        assert!(
            result["instructions"]
                .as_str()
                .is_some_and(|text| text.contains("expect_revision"))
        );
        // It can be cached, and by anyone: it is the same for every caller.
        assert!(result["ttlMs"].as_u64().unwrap() > 0);
        // One of the protocol's two values, and no other: there is no "shared".
        assert!(matches!(
            result["cacheScope"].as_str(),
            Some("public" | "private")
        ));
    }

    #[test]
    fn tools_list_is_the_verbs_and_shows_no_confirmation_string() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let (result, error) = answered(&mut server, &mut state, &modern("tools/list", json!({})));
        assert!(error.is_null(), "{error}");
        let listed = result["tools"].as_array().unwrap();
        assert_eq!(
            listed.len(),
            11,
            "the ten document verbs and the one that photographs"
        );
        let names: Vec<&str> = listed
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "scene_describe",
                "object_get",
                "object_query",
                "scene_diff",
                "object_spawn",
                "object_update",
                "scene_validate",
                "object_destroy",
                "scene_transaction",
                "scene_history",
                "scene_shot",
            ]
        );
        for tool in listed {
            assert_eq!(tool["inputSchema"]["type"], "object", "{}", tool["name"]);
            assert_eq!(
                tool["outputSchema"],
                json!({ "type": "object" }),
                "{}",
                tool["name"]
            );
            assert!(tool["annotations"].is_object(), "{}", tool["name"]);
        }
        let destroy = listed
            .iter()
            .find(|tool| tool["name"] == "object_destroy")
            .unwrap();
        assert!(
            destroy["inputSchema"]["properties"]
                .get("confirm_token")
                .is_none(),
            "a string anyone can write is not a person agreeing: {destroy}"
        );
        assert!(
            destroy["description"].as_str().unwrap().contains("asked"),
            "{destroy}"
        );
        assert_eq!(destroy["annotations"]["destructiveHint"], true);
        assert_eq!(
            result["ttlMs"].as_u64().unwrap(),
            3_600_000,
            "the list does not change while the process lives"
        );
        assert_eq!(result["cacheScope"], "public");
        assert!(result.get("nextCursor").is_none(), "ten fit on one page");
        // `ttlMs` and `cacheScope` are the protocol's, at the top of the
        // result — not tucked into `_meta`.
        assert!(
            result["_meta"].get("ttlMs").is_none(),
            "{}",
            result["_meta"]
        );
    }

    #[test]
    fn tools_list_publishes_underscore_names_alone() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let (result, error) = answered(&mut server, &mut state, &modern("tools/list", json!({})));
        assert!(error.is_null(), "{error}");
        let listed = result["tools"].as_array().unwrap();
        assert_eq!(listed.len(), 11, "the whole verb set, listed and no other");
        // MUT:names-lose-the-dots — the names go to a consumer whose
        // tool-name alphabet has no dot in it, so every published name clears
        // `^[a-z0-9_]+$`; one dotted name on the list is the failure this pins.
        for tool in listed {
            let name = tool["name"].as_str().unwrap();
            assert!(!name.contains('.'), "`{name}` still carries a dot");
            assert!(
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "`{name}` is not a name a `^[a-z0-9_]+$` consumer can take"
            );
            assert!(
                tool["description"].as_str().unwrap().contains("Formerly"),
                "the reader is told what the name was: {}",
                tool["name"]
            );
        }
    }

    #[test]
    fn every_verb_answers_alike_to_its_published_and_its_dotted_name() {
        // MUT:alias-pair-identical-bytes — the dotted spelling is an alias,
        // and an alias that changed one byte of the answer would be a second
        // verb, so both spellings answer the same fixture with the same line.
        // A write runs each spelling against a state of its own, opened at the
        // same revision, so the revision arithmetic cannot separate them; the
        // clock is pinned and the server is one, so a question's token is the
        // same bytes too.
        let verbs: [(&str, &str, Value); 11] = [
            ("scene_describe", "scene.describe", json!({})),
            ("object_get", "object.get", json!({ "id": "plate" })),
            ("object_query", "object.query", json!({ "kind": "ui.text" })),
            (
                "scene_diff",
                "scene.diff",
                json!({ "from_revision": 1, "to_revision": 1 }),
            ),
            (
                "object_spawn",
                "object.spawn",
                json!({ "id": "note", "kind": "ui.text", "config": { "text": "x" }, "expect_revision": 1 }),
            ),
            (
                "object_update",
                "object.update",
                json!({ "id": "plate", "config": { "color": "#111111" }, "expect_revision": 1 }),
            ),
            ("scene_validate", "scene.validate", json!({})),
            (
                "object_destroy",
                "object.destroy",
                json!({ "id": "label", "expect_revision": 1 }),
            ),
            (
                "scene_transaction",
                "scene.transaction",
                json!({
                    "expect_revision": 1,
                    "ops": [
                        { "op": "object.update", "args": { "id": "plate", "config": { "color": "#222222" } } }
                    ]
                }),
            ),
            ("scene_history", "scene.history", json!({ "op": "list" })),
            ("scene_shot", "scene.shot", json!({})),
        ];
        for (published, older, arguments) in verbs {
            let clock = Arc::new(AtomicU64::new(1_000));
            let mut server = Server::new().unwrap().with_clock({
                let clock = clock.clone();
                move || clock.load(Ordering::Relaxed)
            });
            let answer = |server: &mut Server, name: &str| {
                let mut state = fresh();
                let Outcome::Lines(mut lines) =
                    server.handle(&mut state, &call(name, arguments.clone()))
                else {
                    panic!("{name} is answered");
                };
                assert_eq!(lines.len(), 1, "{name}");
                lines.swap_remove(0)
            };
            let by_published = answer(&mut server, published);
            let by_dotted = answer(&mut server, older);
            assert_eq!(by_published, by_dotted, "{published} against {older}");
            let read = parsed(&by_published)["result"].clone();
            if published == "object_destroy" {
                // Removal asks first: the alias took the call to the same
                // question, and neither spelling removed anything.
                assert_eq!(read["resultType"], "input_required", "{published}");
                continue;
            }
            if published == "scene_shot" {
                // No shooter is wired here, so the answer is the refusal —
                // the same refusal under either spelling.
                assert_eq!(read["isError"], true, "{published}");
                continue;
            }
            assert_eq!(read["isError"], false, "{published}: {read}");
            if published == "object_update" {
                assert_eq!(read["structuredContent"]["revision"], 2, "{read}");
            }
        }
    }

    #[test]
    fn a_name_that_resolves_to_nothing_is_refused_as_it_was_written() {
        // MUT:unknown-name-stays-unknown — a mapping that answered every
        // dotted name it was handed would invent tools the list denies, so an
        // unknown spelling, dotted or not, meets the refusal that met it
        // before, spelled the way the caller wrote it.
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        for invented in ["scene.nope", "scene_nope"] {
            let (_, error) = answered(&mut server, &mut state, &call(invented, json!({})));
            assert_eq!(error["code"], -32602, "{invented}");
            assert_eq!(
                error["message"],
                format!("Unknown tool: {invented}"),
                "the caller reads back the spelling it sent"
            );
        }
        assert_eq!(state.edits(), 0);
    }

    #[test]
    fn the_older_handshake_takes_both_spellings_of_a_name_too() {
        // MUT:alias-both-eras — the spelling is resolved ahead of the eras,
        // so a handshake client and a stateless client meet the same names;
        // each request below is one raw line in and one raw line out, the
        // framing the standard streams carry.
        let (mut server, mut state) = opened(false, "2025-06-18");
        for name in ["scene_describe", "scene.describe"] {
            let (result, error) = answered(
                &mut server,
                &mut state,
                &older("tools/call", json!({ "name": name, "arguments": {} })),
            );
            assert!(error.is_null(), "{name}: {error}");
            assert_eq!(result["isError"], false, "{name}");
            assert_eq!(result["structuredContent"]["revision"], 1, "{name}");
        }
    }

    #[test]
    fn a_tool_call_comes_back_as_structure_and_as_text() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let (result, error) = answered(
            &mut server,
            &mut state,
            &call("object.get", json!({ "id": "plate" })),
        );
        assert!(error.is_null(), "{error}");
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"]["id"], "plate");
        assert_eq!(result["structuredContent"]["transform"]["x"], 10.0);
        // The same JSON, for a client that reads only text.
        assert_eq!(result["content"][0]["type"], "text");
        assert_eq!(
            result["content"][0]["text"].as_str().unwrap(),
            line(&result["structuredContent"])
        );
        assert_eq!(
            result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "midori"
        );
    }

    #[test]
    fn a_write_that_reaches_the_wire_reaches_the_scene() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let (result, error) = answered(
            &mut server,
            &mut state,
            &call(
                "object.update",
                json!({
                    "id": "plate",
                    "transform": { "x": 25.0 },
                    "config": { "color": "#58a6ff" },
                    "expect_revision": 1,
                }),
            ),
        );
        assert!(error.is_null(), "{error}");
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["structuredContent"]["revision"], 2);
        assert_eq!(state.edits(), 1, "the window keys off this");
        assert_eq!(
            state.document().find("plate").unwrap().transform.unwrap().x,
            25.0
        );
    }

    #[test]
    fn a_refused_tool_call_is_an_error_result_not_a_protocol_error() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        // Beyond what may be painted.
        let (result, error) = answered(
            &mut server,
            &mut state,
            &call(
                "object.update",
                json!({ "id": "plate", "config": { "invented": 1 }, "expect_revision": 1 }),
            ),
        );
        assert!(
            error.is_null(),
            "a model can fix this, so it is not a protocol error: {error}"
        );
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("not part of object `plate`"),
            "{result}"
        );
        // A write that would break the scene.
        let (result, error) = answered(
            &mut server,
            &mut state,
            &call(
                "object.spawn",
                json!({ "id": "third", "kind": "nope", "expect_revision": 1 }),
            ),
        );
        assert!(error.is_null());
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("refused"),
            "{result}"
        );
        assert_eq!(state.edits(), 0, "nothing above reached the scene");
    }

    #[test]
    fn an_unknown_tool_and_an_unknown_method_are_protocol_errors() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let (result, error) =
            answered(&mut server, &mut state, &call("object.teleport", json!({})));
        assert!(result.is_null());
        assert_eq!(error["code"], -32602);
        assert_eq!(error["message"], "Unknown tool: object.teleport");
        // `ping` is gone from this revision, and pretending otherwise would
        // tell a modern client it is talking to an older server.
        let (result, error) = answered(&mut server, &mut state, &modern("ping", json!({})));
        assert!(result.is_null());
        assert_eq!(error["code"], -32601);
        assert_eq!(error["message"], "Method not found: ping");
        // `name` is what makes a tool call a tool call.
        let (result, error) = answered(
            &mut server,
            &mut state,
            &modern("tools/call", json!({ "arguments": {} })),
        );
        assert!(result.is_null());
        assert_eq!(error["code"], -32602);
    }

    /// The confirmation a first call is answered with.
    fn asked(server: &mut Server, state: &mut SceneState, request: &str) -> String {
        let first = ask(server, state, request);
        assert_eq!(first["result"]["resultType"], "input_required", "{first}");
        let question = &first["result"]["inputRequests"][CONFIRM];
        assert_eq!(question["method"], "elicitation/create");
        assert_eq!(question["params"]["mode"], "form");
        assert_eq!(
            question["params"]["requestedSchema"]["properties"]["confirm"]["type"],
            "boolean"
        );
        assert!(
            first["result"].get("ttlMs").is_none(),
            "an interim result is not cacheable: {first}"
        );
        first["result"]["requestState"].as_str().unwrap().to_owned()
    }

    /// The same call again, with the user's answer and the confirmation.
    fn retry(name: &str, arguments: Value, token: &str, answer: Value) -> String {
        modern(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
                "inputResponses": { CONFIRM: answer },
                "requestState": token,
            }),
        )
    }

    #[test]
    fn removing_an_object_asks_the_user_first() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        // The string in the arguments is dropped before the verb sees it.
        let token = asked(
            &mut server,
            &mut state,
            &call(
                "object.destroy",
                json!({ "id": "label", "expect_revision": 1, "confirm_token": "confirm" }),
            ),
        );
        assert!(!token.is_empty());
        assert_eq!(state.edits(), 0, "nothing was removed by asking");

        // The same call again with the user's yes: removed, and the scene
        // hears of it.
        let (result, error) = answered(
            &mut server,
            &mut state,
            &retry(
                "object.destroy",
                json!({ "id": "label", "expect_revision": 1 }),
                &token,
                yes(),
            ),
        );
        assert!(error.is_null(), "{error}");
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["structuredContent"]["revision"], 2);
        assert_eq!(state.edits(), 1);
        assert!(state.document().find("label").is_none());
    }

    #[test]
    fn a_confirmation_belongs_to_one_request_and_runs_out() {
        let destroy = json!({ "id": "label", "expect_revision": 1 });

        // Declined: not carried out, and said so in the result a model reads.
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let token = asked(
            &mut server,
            &mut state,
            &call("object.destroy", destroy.clone()),
        );
        let text_of = |result: &Value| result["content"][0]["text"].as_str().unwrap().to_owned();
        let (result, error) = answered(
            &mut server,
            &mut state,
            &retry("object.destroy", destroy.clone(), &token, no()),
        );
        assert!(error.is_null());
        assert_eq!(result["isError"], true);
        assert!(
            text_of(&result).contains("declined"),
            "{}",
            text_of(&result)
        );
        // An "accept" with the box unticked is not a yes either.
        let unticked = json!({ "action": "accept", "content": { "confirm": false } });
        let (result, _) = answered(
            &mut server,
            &mut state,
            &retry("object.destroy", destroy.clone(), &token, unticked),
        );
        assert_eq!(result["isError"], true);
        // A question left unanswered on the way back.
        let silent = json!({ "action": "accept" });
        let (result, _) = answered(
            &mut server,
            &mut state,
            &retry("object.destroy", destroy.clone(), &token, silent),
        );
        assert_eq!(result["isError"], true);
        assert!(
            text_of(&result).contains("did not say yes or no"),
            "{}",
            text_of(&result)
        );
        assert_eq!(state.edits(), 0);

        // Given for one request, it is no good for another.
        let other = retry(
            "object.destroy",
            json!({ "id": "plate", "expect_revision": 1 }),
            &token,
            yes(),
        );
        let (result, _) = answered(&mut server, &mut state, &other);
        assert_eq!(result["isError"], true);
        assert!(
            text_of(&result).contains("different request"),
            "{}",
            text_of(&result)
        );

        // Altered on the way through the client: a flipped bit in the tag.
        let mut flipped = token.clone();
        let last = flipped.pop().unwrap();
        flipped.push(if last == '0' { '1' } else { '0' });
        let (result, _) = answered(
            &mut server,
            &mut state,
            &retry("object.destroy", destroy.clone(), &flipped, yes()),
        );
        assert_eq!(result["isError"], true);
        assert!(text_of(&result).contains("altered"), "{}", text_of(&result));

        // Not one this server issued at all.
        for bogus in ["nonsense", "", "aa.bb", "00"] {
            let (result, _) = answered(
                &mut server,
                &mut state,
                &retry("object.destroy", destroy.clone(), bogus, yes()),
            );
            assert_eq!(result["isError"], true, "{bogus:?}");
        }

        // No `requestState` at all: there is nothing to match the answer to.
        let stateless = modern(
            "tools/call",
            json!({
                "name": "object.destroy",
                "arguments": destroy,
                "inputResponses": { CONFIRM: yes() },
            }),
        );
        let (result, _) = answered(&mut server, &mut state, &stateless);
        assert_eq!(result["isError"], true);
        assert!(
            text_of(&result).contains("no `requestState`"),
            "{}",
            text_of(&result)
        );
        // A `requestState` with no answer is half a retry.
        let unanswered = modern(
            "tools/call",
            json!({ "name": "object.destroy", "arguments": { "id": "label", "expect_revision": 1 }, "requestState": token }),
        );
        let (result, _) = answered(&mut server, &mut state, &unanswered);
        assert_eq!(result["isError"], true);
        assert!(
            text_of(&result).contains("no answer"),
            "{}",
            text_of(&result)
        );
        assert_eq!(state.edits(), 0, "none of the above removed anything");

        // It runs out: asked at one time, presented long after.
        let clock = Arc::new(AtomicU64::new(5_000));
        let mut later = Server::new().unwrap().with_clock({
            let clock = clock.clone();
            move || clock.load(Ordering::Relaxed)
        });
        let mut state = fresh();
        let token = asked(
            &mut later,
            &mut state,
            &call(
                "object.destroy",
                json!({ "id": "label", "expect_revision": 1 }),
            ),
        );
        clock.store(5_000 + CONFIRMATION_TTL_SECS + 1, Ordering::Relaxed);
        let (result, _) = answered(
            &mut later,
            &mut state,
            &retry("object.destroy", destroy.clone(), &token, yes()),
        );
        assert_eq!(result["isError"], true);
        assert!(text_of(&result).contains("expired"), "{}", text_of(&result));
        assert_eq!(state.edits(), 0);
        // In time — to the last second — it is good.
        clock.store(5_000 + CONFIRMATION_TTL_SECS, Ordering::Relaxed);
        let mut state = fresh();
        let (result, error) = answered(
            &mut later,
            &mut state,
            &retry("object.destroy", destroy, &token, yes()),
        );
        assert!(error.is_null(), "{error}");
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(state.edits(), 1);
    }

    #[test]
    fn a_confirmation_is_written_against_the_call_not_its_spelling() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let token = asked(
            &mut server,
            &mut state,
            &call(
                "object.destroy",
                json!({ "id": "label", "confirm_token": "confirm", "expect_revision": 1 }),
            ),
        );
        // The retry spells the arguments in another order and repeats the
        // string: the same request, so the same confirmation.
        let respelled = modern(
            "tools/call",
            json!({
                "arguments": { "expect_revision": 1, "confirm_token": "confirm", "id": "label" },
                "inputResponses": { CONFIRM: yes() },
                "requestState": token,
                "name": "object.destroy",
            }),
        );
        let (result, error) = answered(&mut server, &mut state, &respelled);
        assert!(error.is_null(), "{error}");
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(state.edits(), 1);
    }

    #[test]
    fn a_removal_inside_a_transaction_is_asked_about_too() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let operations = json!([
            { "op": "object.update", "args": { "id": "plate", "config": { "color": "#58a6ff" } } },
            { "op": "object.destroy", "args": { "id": "label", "confirm_token": "confirm" } },
        ]);
        let arguments = json!({ "expect_revision": 1, "ops": operations });
        let token = asked(
            &mut server,
            &mut state,
            &call("scene.transaction", arguments.clone()),
        );
        let (scene, _) = answered(&mut server, &mut state, &call("scene.describe", json!({})));
        assert_eq!(
            scene["structuredContent"]["objects"], 2,
            "the whole batch waits: all or none"
        );
        assert_eq!(state.edits(), 0);
        let (result, error) = answered(
            &mut server,
            &mut state,
            &retry("scene.transaction", arguments, &token, yes()),
        );
        assert!(error.is_null(), "{error}");
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["structuredContent"]["applied"], 2);
        assert_eq!(state.revision(), 2, "one revision for the batch");
        assert_eq!(state.edits(), 1);
        assert!(state.document().find("label").is_none());
        assert_eq!(
            state.document().find("plate").unwrap().config["color"].as_str(),
            Some("#58a6ff")
        );
    }

    #[test]
    fn a_client_that_cannot_ask_the_user_is_told_so_and_nothing_is_removed() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let request = modern_mute(
            "tools/call",
            json!({ "name": "object.destroy", "arguments": { "id": "label", "expect_revision": 1 } }),
        );
        let (result, error) = answered(&mut server, &mut state, &request);
        assert!(error.is_null(), "{error}");
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["isError"], true);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("elicitation"), "{text}");
        assert!(text.contains("nothing was changed"), "{text}");
        assert_eq!(state.edits(), 0);
        // Said per request: the next request, from a client that can ask, is
        // asked — the connection does not remember a "no".
        let token = asked(
            &mut server,
            &mut state,
            &call(
                "object.destroy",
                json!({ "id": "label", "expect_revision": 1 }),
            ),
        );
        assert!(!token.is_empty());
    }

    #[test]
    fn the_old_handshake_puts_the_connection_on_the_old_semantics() {
        let (mut server, mut state) = opened(true, "2025-06-18");
        // Another handshake on the same connection: answered again, and now
        // for the revision it names.
        let again = json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "c", "version": "1" } }
        });
        let (result, error) = answered(&mut server, &mut state, &again.to_string());
        assert!(error.is_null(), "{error}");
        assert_eq!(result["protocolVersion"], "2025-11-25");
        assert_eq!(result["capabilities"], json!({ "tools": {} }));
        assert_eq!(result["serverInfo"]["name"], "midori");
        assert!(result["instructions"].as_str().is_some());
        assert!(
            result.get("resultType").is_none(),
            "that field is not of these semantics"
        );

        // `ping` is this era's liveness check.
        let (result, error) = answered(&mut server, &mut state, &older("ping", json!({})));
        assert!(error.is_null(), "{error}");
        assert_eq!(result, json!({}), "{result}");
        // A notification is noted and not answered.
        let noted = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string();
        assert_eq!(server.handle(&mut state, &noted), Outcome::Quiet);

        // No `_meta` is needed now, and no result says what it is.
        let (result, error) = answered(&mut server, &mut state, &older("tools/list", json!({})));
        assert!(error.is_null(), "{error}");
        assert_eq!(result["tools"].as_array().unwrap().len(), 11);
        assert!(result.get("resultType").is_none());
        assert!(
            result.get("ttlMs").is_none(),
            "caching hints belong to the newer semantics"
        );
        let (result, error) = answered(
            &mut server,
            &mut state,
            &older(
                "tools/call",
                json!({ "name": "object.get", "arguments": { "id": "plate" } }),
            ),
        );
        assert!(error.is_null(), "{error}");
        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"]["id"], "plate");
        // An unknown method is still unknown.
        let (_, error) = answered(
            &mut server,
            &mut state,
            &older("server/discover", json!({})),
        );
        assert_eq!(error["code"], -32601);
    }

    #[test]
    fn a_handshake_for_an_unknown_revision_is_answered_with_the_newest_old_one() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let open = json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": { "protocolVersion": "1999-01-01", "capabilities": {}, "clientInfo": { "name": "c", "version": "1" } }
        });
        let (result, error) = answered(&mut server, &mut state, &open.to_string());
        assert!(error.is_null(), "{error}");
        assert_eq!(result["protocolVersion"], "2025-11-25");
        // And `initialize` without a version is not a handshake.
        let no_version =
            json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {} }).to_string();
        let (_, error) = answered(&mut server, &mut state, &no_version);
        assert_eq!(error["code"], -32602);
    }

    #[test]
    fn on_the_old_semantics_the_server_asks_the_user_itself_and_waits_for_the_answer() {
        let (mut server, mut state) = opened(true, "2025-06-18");
        let remove = |call_id: u64, revision: u64| {
            json!({
                "jsonrpc": "2.0", "id": call_id, "method": "tools/call",
                "params": { "name": "object.destroy", "arguments": { "id": "label", "expect_revision": revision } }
            })
            .to_string()
        };
        // The call: what comes back is the server's own request, with an id
        // of its own — not an answer to the call.
        let Outcome::Lines(lines) = server.handle(&mut state, &remove(7, 1)) else {
            panic!("the server must ask");
        };
        assert_eq!(lines.len(), 1);
        let question = parsed(&lines[0]);
        assert_eq!(question["method"], "elicitation/create");
        assert_ne!(question["id"], 7, "it is a request of the server's own");
        assert_eq!(
            question["params"]["requestedSchema"]["properties"]["confirm"]["type"],
            "boolean"
        );
        assert!(
            question["params"]["message"]
                .as_str()
                .unwrap()
                .contains("`label`"),
            "{question}"
        );
        assert_eq!(state.edits(), 0);

        // An answer to something else is not it, and the question stands.
        let elsewhere = json!({ "jsonrpc": "2.0", "id": "some-other-id", "result": { "action": "accept", "content": { "confirm": true } } }).to_string();
        assert_eq!(server.handle(&mut state, &elsewhere), Outcome::Quiet);
        assert_eq!(state.edits(), 0);

        // The user's yes, to the right id: the call is finished, under the
        // call's own id.
        let yes = json!({
            "jsonrpc": "2.0", "id": question["id"],
            "result": { "action": "accept", "content": { "confirm": true } }
        })
        .to_string();
        let Outcome::Lines(lines) = server.handle(&mut state, &yes) else {
            panic!("the call must be finished");
        };
        let settled = parsed(&lines[0]);
        assert_eq!(settled["id"], 7);
        assert_eq!(settled["result"]["isError"], false);
        assert_eq!(settled["result"]["structuredContent"]["revision"], 2);
        assert!(
            settled["result"].get("resultType").is_none(),
            "still the old semantics"
        );
        assert_eq!(state.edits(), 1);

        // A second removal, cancelled while the user is thinking: nothing is
        // left waiting, and the answer that comes anyway is not an answer.
        let Outcome::Lines(lines) = server.handle(&mut state, &remove(8, 2)) else {
            panic!("the server must ask");
        };
        let question = parsed(&lines[0]);
        let cancel = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 8, "reason": "changed my mind" } }).to_string();
        assert_eq!(server.handle(&mut state, &cancel), Outcome::Quiet);
        let late = json!({
            "jsonrpc": "2.0", "id": question["id"],
            "result": { "action": "accept", "content": { "confirm": true } }
        })
        .to_string();
        assert_eq!(server.handle(&mut state, &late), Outcome::Quiet);
        assert_eq!(state.edits(), 1, "the cancelled call removed nothing");

        // Declined is finished too, and says so.
        let Outcome::Lines(lines) = server.handle(&mut state, &remove(9, 2)) else {
            panic!("the server must ask");
        };
        let question = parsed(&lines[0]);
        let no =
            json!({ "jsonrpc": "2.0", "id": question["id"], "result": { "action": "decline" } })
                .to_string();
        let Outcome::Lines(lines) = server.handle(&mut state, &no) else {
            panic!("the call must be finished");
        };
        let settled = parsed(&lines[0]);
        assert_eq!(settled["id"], 9);
        assert_eq!(settled["result"]["isError"], true);
        assert!(
            settled["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("declined")
        );
        assert_eq!(state.edits(), 1);

        // A client that could not answer the question, on these semantics.
        let (mut server, mut state) = opened(true, "2025-06-18");
        let Outcome::Lines(lines) = server.handle(&mut state, &remove(11, 1)) else {
            panic!("the server must ask");
        };
        let question = parsed(&lines[0]);
        let failed = json!({ "jsonrpc": "2.0", "id": question["id"], "error": { "code": -32601, "message": "no elicitation here" } }).to_string();
        let Outcome::Lines(lines) = server.handle(&mut state, &failed) else {
            panic!("the call must be finished");
        };
        let settled = parsed(&lines[0]);
        assert_eq!(settled["id"], 11);
        assert_eq!(settled["result"]["isError"], true);
        let text = settled["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("could not be put to the user") && text.contains("no elicitation here"),
            "{text}"
        );
        assert_eq!(state.edits(), 0);
    }

    #[test]
    fn a_client_that_cannot_be_asked_is_told_so_on_the_old_semantics_too() {
        let (mut server, mut state) = opened(false, "2025-06-18");
        let remove = older(
            "tools/call",
            json!({ "name": "object.destroy", "arguments": { "id": "label", "expect_revision": 1 } }),
        );
        let (result, error) = answered(&mut server, &mut state, &remove);
        assert!(error.is_null());
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("elicitation")
        );
        assert_eq!(state.edits(), 0);
    }

    #[test]
    fn a_line_that_is_not_a_message_is_answered_and_nothing_else_happens() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        // Each line, the code it is answered with, and the id that answer
        // carries: null when no id could be read, and otherwise the id there
        // was — that is how a client matches an error to what it sent.
        let cases: [(&str, i64, Value); 9] = [
            ("", -32700, Value::Null),
            ("not json at all", -32700, Value::Null),
            (
                "[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}]",
                -32600,
                Value::Null,
            ),
            ("42", -32600, Value::Null),
            // The id was read before anything else was found wrong with it.
            (
                r#"{"jsonrpc":"1.0","id":1,"method":"tools/list"}"#,
                -32600,
                json!(1),
            ),
            (
                r#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#,
                -32600,
                Value::Null,
            ),
            // An id that is neither a string nor a number cannot be answered
            // to, so the answer has none.
            (
                r#"{"jsonrpc":"2.0","id":{"an":"object"},"method":"tools/list"}"#,
                -32600,
                Value::Null,
            ),
            (r#"{"jsonrpc":"2.0","method":42}"#, -32600, Value::Null),
            (
                r#"{"jsonrpc":"2.0","id":"abc","method":"tools/list","params":[1,2]}"#,
                -32602,
                json!("abc"),
            ),
        ];
        for (text, code, id) in cases {
            let Outcome::Lines(lines) = server.handle(&mut state, text) else {
                panic!("{text:?} must be answered");
            };
            assert_eq!(lines.len(), 1, "{text:?}");
            let answer = parsed(&lines[0]);
            assert_eq!(answer["error"]["code"], code, "{text:?}: {answer}");
            assert_eq!(answer["id"], id, "{text:?}: {answer}");
            assert!(answer["error"]["message"].as_str().is_some());
        }
        // A message that is neither a request nor an answer.
        let neither = json!({ "jsonrpc": "2.0", "id": 5, "result": {}, "error": {} }).to_string();
        let (_, error) = answered(&mut server, &mut state, &neither);
        assert_eq!(error["code"], -32600);
        let nameless = json!({ "jsonrpc": "2.0", "id": 5, "params": {} }).to_string();
        let (_, error) = answered(&mut server, &mut state, &nameless);
        assert_eq!(error["code"], -32600);
        assert_eq!(state.edits(), 0);
    }

    #[test]
    fn every_line_written_is_one_message_with_no_line_break_in_it() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        // Text with every line break JSON has an escape for, plus the Unicode
        // ones it leaves alone: none may end the line early.
        let text = "first\nsecond\rthird\u{2028}fourth\u{0085}fifth";
        let (result, error) = answered(
            &mut server,
            &mut state,
            &call(
                "object.update",
                json!({ "id": "label", "config": { "text": text }, "expect_revision": 1 }),
            ),
        );
        assert!(error.is_null(), "{error}");
        assert!(result["structuredContent"]["digest"].is_string());
        let Outcome::Lines(lines) =
            server.handle(&mut state, &call("object.get", json!({ "id": "label" })))
        else {
            panic!("object.get answers");
        };
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains(['\n', '\r']), "{}", lines[0]);
        assert!(
            lines[0].contains("\\n") && lines[0].contains("\\r"),
            "{}",
            lines[0]
        );
        // U+2028 is a valid character of a JSON string and is left as it is:
        // a reader that splits on anything but `\n` would cut this in two.
        assert!(lines[0].contains('\u{2028}'), "{}", lines[0]);
        let back = parsed(&lines[0]);
        assert_eq!(back["result"]["structuredContent"]["config"]["text"], text);
    }

    #[test]
    fn a_confirmation_survives_its_own_spelling_and_nothing_else_does() {
        let key = Confirmations::fresh().unwrap();
        let arguments = json!({ "id": "label", "expect_revision": 1 });
        let token = key.issue("object.destroy", &arguments, 1_000);
        assert_eq!(
            key.verify(&token, "object.destroy", &arguments, 1_000),
            Ok(())
        );
        // The same arguments, written out with their keys in another order.
        let respelled = json!({ "expect_revision": 1, "id": "label" });
        assert_eq!(
            key.verify(&token, "object.destroy", &respelled, 1_000),
            Ok(())
        );
        // Every other difference is a different request, or not a token.
        assert!(
            key.verify(
                &token,
                "object.destroy",
                &json!({ "id": "plate", "expect_revision": 1 }),
                1_000
            )
            .is_err()
        );
        assert!(
            key.verify(&token, "object.spawn", &arguments, 1_000)
                .is_err()
        );
        assert_eq!(
            key.verify(
                &token,
                "object.destroy",
                &arguments,
                1_000 + CONFIRMATION_TTL_SECS
            ),
            Ok(()),
            "in time to the last second"
        );
        assert!(
            key.verify(
                &token,
                "object.destroy",
                &arguments,
                1_001 + CONFIRMATION_TTL_SECS
            )
            .is_err()
        );
        // A key of another process did not sign it.
        assert!(
            Confirmations::fresh()
                .unwrap()
                .verify(&token, "object.destroy", &arguments, 1_000)
                .is_err()
        );
        for broken in ["", ".", "zz.zz", &token[..token.len() - 1], "ff"] {
            assert!(
                key.verify(broken, "object.destroy", &arguments, 1_000)
                    .is_err(),
                "{broken:?}"
            );
        }
        // A flipped bit, in the payload as in the tag, is an alteration.
        let (payload, tag) = token.split_once('.').unwrap();
        let mut payload = payload.to_owned();
        payload.replace_range(0..1, if &payload[..1] == "0" { "1" } else { "0" });
        assert!(
            key.verify(
                &format!("{payload}.{tag}"),
                "object.destroy",
                &arguments,
                1_000
            )
            .is_err()
        );
    }

    #[test]
    fn reading_a_line_separates_what_kind_of_message_it_is() {
        assert_eq!(
            read(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"cursor":"x"}}"#),
            Incoming::Request {
                id: json!(1),
                method: "tools/list".into(),
                params: json!({ "cursor": "x" }).as_object().unwrap().clone(),
            }
        );
        // No params is an empty map, not an error.
        assert!(matches!(
            read(r#"{"jsonrpc":"2.0","id":"a","method":"ping"}"#),
            Incoming::Request { params, .. } if params.is_empty()
        ));
        assert!(matches!(
            read(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            Incoming::Notification { method, .. } if method == "notifications/initialized"
        ));
        assert!(matches!(
            read(r#"{"jsonrpc":"2.0","id":"q","result":{"action":"accept"}}"#),
            Incoming::Response { id, answer: Ok(_) } if id == "q"
        ));
        assert!(matches!(
            read(r#"{"jsonrpc":"2.0","id":"q","error":{"code":-1,"message":"no"}}"#),
            Incoming::Response { answer: Err(_), .. }
        ));
    }

    #[test]
    fn a_modern_notification_is_noted_and_a_cancelled_call_has_nothing_left_to_finish() {
        let mut server = Server::new().unwrap();
        let mut state = fresh();
        let noted = json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": { "requestId": 1, "reason": "user changed their mind" }
        })
        .to_string();
        assert_eq!(server.handle(&mut state, &noted), Outcome::Quiet);
        assert_eq!(state.edits(), 0);
    }
}
