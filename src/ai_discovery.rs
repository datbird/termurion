//! Ollama model discovery and its cache: the `/api/tags` and `/api/show` requests over the
//! `Transport`, their parsing, and the per-server cache the model pickers and dynamic entries
//! read. Pure over `Transport`; ports `AITerm/OllamaModelDiscovery.swift` (`OD`) and
//! `AITerm/OllamaModelCache.swift` (`OC`), with the Settings texts of
//! `Settings/GeneralPreferencesViewController.m` (`G`). Discovery sends no user content and
//! bypasses the consent gate and `aiProxy`, as iTerm2's direct URLSession calls do (ruling
//! 12b-5, Review Focus 9).

use crate::ai_catalog::{Feature, Model};
use crate::ai_settings::{Api, Vendor};
use crate::ai_model::{Discovered, Server, DEFAULT_CONTEXT};
use crate::ai_models::{self, OLLAMA_ENDPOINT};
use crate::ai_policy;
use crate::ai_transport::{self, Call, HttpEvent, HttpRequest, Notify, Options, Proxy, Transport};
use crate::globals::Globals;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Each discovery request's idle timeout (`OC:110`).
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// A healthy server is asked again after this long (`OC:111`).
pub const HEALTHY_TTL: Duration = Duration::from_secs(300);
/// A failing server is asked again after this long (`OC:112`).
pub const RETRY_TTL: Duration = Duration::from_secs(5);
/// Automatic retries after a failure; a forced refresh always runs (`OC:115`, `OC:358`).
pub const MAX_RETRIES: u32 = 6;
/// Empty lists in a row after which a server that had models is believed empty (`OC:120`).
pub const EMPTY_STREAK: u32 = 3;
/// The most `/api/show` calls one refresh has out at once; the rest wait their turn (final
/// review ruling: a server listing thousands of models never gets thousands of connections).
pub const SHOW_WORKERS: usize = 4;
/// iTerm2's defaults key for the persisted models, the top-level key of the cache file.
pub const PERSIST_KEY: &str = "NoSyncOllamaDiscoveredModels";

/// The chat paths discovery strips to find the server's base (`OD:19-31`).
const CHAT_SUFFIXES: [&str; 4] = ["/api/chat", "/api/generate", "/v1/chat/completions", "/v1/completions"];

/// A URL cut at the end of its authority and at the end of its path: ("scheme://authority",
/// path, "?query#fragment").
fn split_url(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let end = scheme.len() + 3 + rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let after = &url[end..];
    let path_end = after.find(['?', '#']).unwrap_or(after.len());
    Some((&url[..end], &after[..path_end], &after[path_end..]))
}

/// The endpoint with a scheme: a scheme-less "host:port[/path]" reads as http (`OD:36-42`).
fn with_scheme(endpoint: &str) -> String {
    if ai_policy::url_parts(endpoint).is_none() && !endpoint.contains("://") {
        format!("http://{endpoint}")
    } else {
        endpoint.to_string()
    }
}

/// A discovery URL at the same base as the chat path: the scheme, authority (userinfo too),
/// query and fragment kept, a recognized chat suffix replaced, any other path dropped
/// (`OD:35-55`).
fn discovery_url(endpoint: &str, api_path: &str) -> Result<String, String> {
    let url = with_scheme(endpoint);
    let parts = ai_policy::url_parts(&url).and(split_url(&url));
    let Some((head, path, tail)) = parts else { return Err(no_tags_url(endpoint)) };
    let base = CHAT_SUFFIXES.iter().find_map(|s| path.strip_suffix(s)).unwrap_or("");
    Ok(format!("{head}{base}{api_path}{tail}"))
}

/// The server's `/api/tags` (`OD:60-62`).
pub fn tags_url(endpoint: &str) -> Result<String, String> {
    discovery_url(endpoint, "/api/tags")
}

/// The server's `/api/show` (`OD:333-335`).
pub fn show_url(endpoint: &str) -> Result<String, String> {
    discovery_url(endpoint, "/api/show")
}

/// "scheme://host:port" of the server behind an endpoint, an IPv6 host bracketed, without the
/// userinfo; the endpoint itself when it names no server (`OD:202-214`).
pub fn server_label(endpoint: &str) -> String {
    let Ok(url) = tags_url(endpoint) else { return endpoint.to_string() };
    let Some((head, _, _)) = split_url(&url) else { return endpoint.to_string() };
    let (scheme, authority) = head.split_once("://").unwrap_or(("", head));
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, after) = match hostport.strip_prefix('[') {
        Some(inner) => inner.split_once(']').unwrap_or((inner, "")),
        None => hostport.split_once(':').map_or((hostport, ""), |(h, p)| (h, p)),
    };
    let port = after.trim_start_matches(':');
    let host = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
    if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
        format!("{scheme}://{host}:{port}")
    } else {
        format!("{scheme}://{host}")
    }
}

/// One installed model as `/api/tags` describes it; `/api/show` may complete it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub context: i64,
    pub capabilities: Option<Vec<String>>,
}

/// One `models` element; None when it is malformed, which skips only that element (`OD:78-99`).
fn found_of(v: &Value) -> Option<Found> {
    let o = v.as_object()?;
    let name = o.get("name")?.as_str()?.to_string();
    let capabilities = match o.get("capabilities") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(a.iter().map(|c| c.as_str().map(str::to_string)).collect::<Option<Vec<_>>>()?),
        Some(_) => return None,
    };
    let context = match o.get("details") {
        None | Some(Value::Null) => None,
        Some(Value::Object(d)) => match d.get("context_length") {
            None | Some(Value::Null) => None,
            Some(n) => Some(n.as_i64()?),
        },
        Some(_) => return None,
    };
    Some(Found { name, context: context.unwrap_or(DEFAULT_CONTEXT), capabilities })
}

/// The `models` array of a body, or None when the body is not `{models: [...]}`.
fn models_array(body: &[u8]) -> Option<Vec<Value>> {
    match serde_json::from_slice::<Value>(body).ok()? {
        Value::Object(mut o) => match o.remove("models")? {
            Value::Array(a) => Some(a),
            _ => None,
        },
        _ => None,
    }
}

/// An `/api/tags` body in server order (`OD:136-157`); Err when it is not a tags answer at all
/// (an error page, a proxy's 401 page), which the cache counts as a failure.
pub fn parse_tags(body: &[u8]) -> Result<Vec<Found>, String> {
    let list = models_array(body).ok_or_else(|| "not an /api/tags answer".to_string())?;
    Ok(list.iter().filter_map(found_of).collect())
}

/// The models `/api/tags` fully described (capabilities and a positive context), which need no
/// `/api/show` (`OD:106-113`).
fn fully_described(body: &[u8]) -> HashSet<String> {
    let Some(list) = models_array(body) else { return HashSet::new() };
    list.iter()
        .filter(|v| v.get("capabilities").is_some_and(|c| !c.is_null()) && v.pointer("/details/context_length").and_then(Value::as_i64).is_some_and(|n| n > 0))
        .filter_map(found_of)
        .map(|f| f.name)
        .collect()
}

/// A JSON number as `NSNumber.intValue` reads it.
fn int_of(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))
}

/// Whether a `model_info` key belongs to a vision or projector block (`OD:397-399`).
fn projector_key(key: &str) -> bool {
    key.starts_with("clip.") || key.starts_with("mmproj") || key.contains(".vision.")
}

/// An `/api/show` body's capabilities (an empty list is authoritative) and context window: the
/// model's own architecture's, else the largest text-model one (`OD:361-393`).
pub fn parse_show(body: &[u8]) -> (Option<Vec<String>>, Option<i64>) {
    let Ok(Value::Object(json)) = serde_json::from_slice::<Value>(body) else { return (None, None) };
    let capabilities = json.get("capabilities").and_then(Value::as_array).and_then(|a| a.iter().map(|c| c.as_str().map(str::to_string)).collect::<Option<Vec<_>>>());
    let context = json.get("model_info").and_then(Value::as_object).and_then(|info| {
        let own = info.get("general.architecture").and_then(Value::as_str).and_then(|arch| info.get(&format!("{arch}.context_length"))).and_then(int_of);
        own.or_else(|| info.iter().filter(|(k, _)| k.ends_with(".context_length") && !projector_key(k)).filter_map(|(_, v)| int_of(v)).max())
    });
    (capabilities, context)
}

/// A discovered model as a request uses it (`OD:140-168`): always streaming, the capabilities
/// as features, the context as both token limits.
pub fn to_model(found: &Found, endpoint: &str) -> Model {
    let caps: HashSet<&str> = found.capabilities.iter().flatten().map(String::as_str).collect();
    let mut m = crate::ai_model::pending_ollama_model();
    m.name = found.name.clone();
    m.url = endpoint.to_string();
    m.context_window_tokens = found.context;
    m.max_response_tokens = found.context;
    for (cap, feature) in [("tools", Feature::FunctionCalling), ("thinking", Feature::ConfigurableThinking), ("vision", Feature::Vision)] {
        if caps.contains(cap) {
            m.features.insert(feature);
        }
    }
    m
}

/// The cache's key for an endpoint reached with a set of headers (`OC:92-108`): the endpoint
/// alone without headers, else "|" and the first 8 bytes of SHA-256 over the sorted
/// "name\u{1}value" pairs joined by "\u{1}", so a credential never appears in the key.
pub fn bucket_key(endpoint: &str, headers: &[(String, String)]) -> String {
    use sha2::{Digest, Sha256};
    if headers.is_empty() {
        return endpoint.to_string();
    }
    let mut fields: Vec<String> = headers.iter().map(|(n, v)| format!("{n}\u{1}{v}")).collect();
    fields.sort();
    let digest = Sha256::digest(fields.join("\u{1}").as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{endpoint}|{hex}")
}

/// The models `found` holds for a server reached with these headers (one bucket).
pub fn models_at<'a>(found: &'a Discovered, endpoint: &str, headers: &[(String, String)]) -> &'a [Model] {
    let key = bucket_key(endpoint, headers);
    found.servers.iter().find(|s| bucket_key(&s.endpoint, &s.headers) == key).map_or(&[], |s| &s.models)
}

/// Their names, in server order (`OC:175-181`, the editor's popups).
pub fn names_at(found: &Discovered, endpoint: &str, headers: &[(String, String)]) -> Vec<String> {
    models_at(found, endpoint, headers).iter().map(|m| m.name.clone()).collect()
}

/// The names path's reading of an `/api/tags` body (`OD:219-254`): the names in server order,
/// or `NO_MODELS` for an empty list or a body that is not a tags answer.
pub fn names(outcome_body: &[u8]) -> Result<Vec<String>, String> {
    let names: Vec<String> = parse_tags(outcome_body).unwrap_or_default().into_iter().map(|f| f.name).collect();
    if names.is_empty() {
        Err(NO_MODELS.to_string())
    } else {
        Ok(names)
    }
}

/// Single-model Fetch Models' answer once the refresh finished (`G:1400-1424`): a transport
/// failure's text, `NO_MODELS` for an unparseable answer or an empty server, else the names the
/// cache now holds for that server.
pub fn fetched_names(o: &Outcome, names: &[String]) -> Result<Vec<String>, String> {
    if o.failed {
        return Err(o.error.clone().unwrap_or_else(|| NO_MODELS.to_string()));
    }
    if names.is_empty() {
        return Err(NO_MODELS.to_string());
    }
    Ok(names.to_vec())
}

// Texts (`OD:224-249`, `G:1045-1058`, `G:1350-1424`, `G:2798-2812`, `G:3064-3104`).
pub fn no_tags_url(endpoint: &str) -> String {
    format!("Could not derive an /api/tags URL from \u{201c}{endpoint}\u{201d}.")
}
pub fn unreachable(host: &str, error: &str) -> String {
    format!("Could not reach the server at {host} to list its models: {error}")
}
/// iTerm2's text for a URLSession answer with no data, which WinHTTP never gives (a completed
/// request always has a body, possibly empty); kept for the record, unused.
pub const NO_RESPONSE: &str = "Ollama returned no response.";
pub const NO_MODELS: &str = "No installed models were found on the Ollama server.";
pub const PROBE_TITLE: &str = "Contacting Ollama\u{2026}";
pub const PROBE_BODY: &str = "Fetching the models installed on your local Ollama server.";
pub const UNREACHABLE_TITLE: &str = "Could Not Reach Ollama";
pub fn unreachable_body(endpoint: &str) -> String {
    format!("Could not reach the Ollama server at {endpoint}. Make sure Ollama is running, then try again.")
}
pub const NO_MODELS_FOUND: &str = "No models found (is Ollama running?)";
pub const SAME_AS_REGULAR: &str = "Same as regular model";
pub use crate::ai_models::{FETCH_MODELS, REFRESH_MODELS};
pub const FETCHING: &str = "Fetching\u{2026}";
pub const NO_MODELS_DISCOVERED: &str = "No models discovered (click Refresh Models)";
pub const REACH_SERVER_TITLE: &str = "Could Not Reach Server";
pub const REACH_SERVER_BODY: &str = "Could not reach the Ollama server to list its models. Check that it is running and the URL is correct.";
pub const REFRESHED_TITLE: &str = "Models Refreshed";
pub fn refreshed_body(count: usize) -> String {
    format!("Found {count} installed models. Choose one from the Model popup, or \u{201c}All installed models\u{201d} to expose every one.")
}
pub const FETCH_FAILED_TITLE: &str = "Could Not Fetch Models";
pub const ALL_INSTALLED: &str = "All installed models";
pub const MISSING_URL_TITLE: &str = "Missing URL";
pub const MISSING_URL_BODY: &str = "Enter the server URL before fetching models.";

// Fetch Models for every API but Ollama's native one and Gemini (`AIModelListDiscovery.swift`):
// OpenAI- and Anthropic-compatible servers (vLLM, LM Studio, llama.cpp, LiteLLM, hosted
// gateways) list their models at GET <base>/models as {"data":[{"id":...}]}. It runs when the
// person presses the button, never on a timer or at startup, and gives up after `TIMEOUT`.

/// Whether Fetch Models can list this API's models by `/models` (`supports(api:)`).
pub fn lists_models(api: Api) -> bool {
    matches!(api, Api::ChatCompletions | Api::Completions | Api::Responses | Api::EarlyO1 | Api::DeepSeek | Api::Anthropic)
}

/// A key as the request carries it, hidden from `Debug`. A request that names none sends none.
#[derive(Clone, PartialEq, Eq)]
pub struct ListKey(pub String);

impl std::fmt::Debug for ListKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ListKey(..)")
    }
}

/// What the editor's Fetch Models asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListRequest {
    pub endpoint: String,
    pub api: Api,
    pub headers: Vec<(String, String)>,
    pub key: Option<ListKey>,
}

/// The path of the listing for an endpoint path (`modelsPath`): a base URL is first completed to
/// the endpoint chat would post to (the same rule, so the two agree) and a recognized suffix is
/// swapped for `/models`. A path that already is the listing (pasted from a server's docs) is kept;
/// any other path is taken as a base the listing lives under.
fn models_path(raw: &str, api: Api) -> String {
    let mut path = ai_policy::endpoint_path_for_base(raw, api).unwrap_or_else(|| raw.to_string());
    while path.ends_with('/') {
        path.pop();
    }
    if path.ends_with("/models") {
        return path;
    }
    for suffix in ["/chat/completions", "/completions", "/messages", "/responses"] {
        if let Some(base) = path.strip_suffix(suffix) {
            return format!("{base}/models");
        }
    }
    format!("{path}/models")
}

/// The listing URL beside an endpoint, or None for an endpoint with the model in its path (it
/// names one model, not a server to list) and one that cannot be parsed. A scheme-less
/// `host:port` is taken as http, as chat reads it. Anthropic pages its listing at 20 models, so
/// its maximum page is asked for unless the URL sets a limit.
pub fn models_url(endpoint: &str, api: Api) -> Option<String> {
    if endpoint.contains("{{MODEL}}") || !lists_models(api) {
        return None;
    }
    let url = ai_policy::complete_scheme(endpoint.trim());
    ai_policy::url_parts(&url)?;
    let (head, path, tail) = split_url(&url)?;
    let mut out = format!("{head}{}{tail}", models_path(path, api));
    if api == Api::Anthropic && !query_has(&out, "limit") {
        let (before, fragment) = match out.find('#') {
            Some(at) => (out[..at].to_string(), out[at..].to_string()),
            None => (out.clone(), String::new()),
        };
        let join = if before.contains('?') { "&" } else { "?" };
        out = format!("{before}{join}limit=1000{fragment}");
    }
    Some(out)
}

fn query_has(url: &str, name: &str) -> bool {
    let no_fragment = url.split('#').next().unwrap_or("");
    no_fragment.split_once('?').is_some_and(|(_, q)| q.split('&').any(|p| p.split('=').next() == Some(name)))
}

/// The URL for an error message, without userinfo (a password) or a query (which may carry a
/// token), so neither reaches the screen or a screenshot attached to a bug report. Text that is not
/// a URL comes back unchanged.
pub fn display_url(url: &str) -> String {
    let Some((head, path, _)) = split_url(url) else { return url.to_string() };
    let (scheme, authority) = head.split_once("://").unwrap_or(("", head));
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if hostport.is_empty() {
        return url.to_string();
    }
    format!("{scheme}://{hostport}{path}")
}

/// The GET request (`modelsRequest`): the key in the header the API carries its credential in,
/// exactly as a chat request would, none when the configuration withholds it; Anthropic-compatible
/// servers may need the version header on every request. Custom headers merge last, so a token
/// the person set there wins. Err is the text of a URL that lists nothing.
pub fn models_request(r: &ListRequest) -> Result<HttpRequest, String> {
    let Some(url) = models_url(&r.endpoint, r.api) else {
        return Err(bad_models_url(&display_url(&r.endpoint)));
    };
    let base = match &r.key {
        Some(key) => ai_policy::auth_headers(&ai_policy::complete_scheme(&r.endpoint), r.api, &key.0),
        None if r.api == Api::Anthropic => vec![("anthropic-version".to_string(), "2023-06-01".to_string())],
        None => Vec::new(),
    };
    Ok(HttpRequest { method: "GET", url, headers: ai_policy::merged_headers(&base, &r.headers), body: Vec::new(), stream: false })
}

/// Model ids from a `/models` body, in server order keeping only the first occurrence of each
/// id; empty for a body that is not the expected shape, so the caller reports "no models" rather
/// than failing on it. One malformed element does not fail the list.
pub fn model_ids(body: &[u8]) -> Vec<String> {
    let Ok(Value::Object(mut o)) = serde_json::from_slice::<Value>(body) else { return Vec::new() };
    let Some(Value::Array(data)) = o.remove("data") else { return Vec::new() };
    let mut seen = HashSet::new();
    data.iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty() && seen.insert(*id))
        .map(str::to_string)
        .collect()
}

/// The key a chat request for this editor configuration would send, without prompting for one
/// (Fetch Models never prompts: a missing key is fine for the many servers whose listing is
/// public): None when the configuration withholds it (a local or unrecognized host, or "None"),
/// when the model uses its own key and none is typed, or when no key is stored. `stored` reads the
/// vendor's key and is asked only when a stored key is what would be sent; `typed` is the key
/// typed for the model's own key, which may not be saved yet.
pub fn listing_key(model: &Model, typed: Option<&str>, stored: &mut dyn FnMut(Vendor) -> Option<String>) -> Option<ListKey> {
    let key = match ai_policy::key_policy(&model.url, model.api, crate::ai_keys::choice_of(model)) {
        ai_policy::KeyPolicy::VendorKey => stored(crate::ai_keys::key_vendor(model)),
        ai_policy::KeyPolicy::ModelKey => typed.map(str::to_string),
        _ => None,
    }?;
    let key = key.trim();
    (!key.is_empty() && key != crate::ai_turn::REVIEW_KEY).then(|| ListKey(key.to_string()))
}

pub fn bad_models_url(shown: &str) -> String {
    format!("Could not work out where \u{201c}{shown}\u{201d} lists its models.")
}

pub fn models_unreachable(shown: &str, error: &str) -> String {
    format!("Could not reach {shown} to list its models: {error}")
}

pub fn models_http_error(shown: &str, status: u32) -> String {
    format!("{shown} returned HTTP status {status}. The server may not support listing models, or may need authentication.")
}

pub fn models_none(shown: &str) -> String {
    format!("{shown} did not list any models.")
}

/// A Fetch Models request in flight.
pub struct ModelList {
    call: Option<Box<dyn Call>>,
    shown: String,
    /// An answer known before any request (a URL that lists nothing).
    early: Option<Result<Vec<String>, String>>,
}

impl ModelList {
    /// Sends the request, over the proxy the AI requests use and with `TIMEOUT` as its idle time.
    pub fn start(r: &ListRequest, proxy: &Proxy, transport: &dyn Transport, notify: Notify) -> ModelList {
        match models_request(r) {
            Err(e) => ModelList { call: None, shown: String::new(), early: Some(Err(e)) },
            Ok(request) => {
                let shown = display_url(&request.url);
                ModelList { call: Some(transport.start(request, options_with(proxy), notify)), shown, early: None }
            }
        }
    }

    /// The names (never empty), or the text to show; None while the request runs.
    pub fn poll(&mut self) -> Option<Result<Vec<String>, String>> {
        if let Some(answer) = self.early.take() {
            return Some(answer);
        }
        let (body, error) = poll(self.call.as_mut()?.as_mut())?;
        self.call = None;
        if let Some(bare) = transport_failure(&error) {
            return Some(Err(models_unreachable(&self.shown, &bare)));
        }
        // A status other than 200 arrives as an error text; any 2xx is an answer.
        let status = error.as_deref().and_then(|e| e.strip_prefix("HTTP request failed with status ")).and_then(|r| r.strip_suffix('.')).and_then(|n| n.parse::<u32>().ok());
        if let Some(status) = status.filter(|s| !(200..300).contains(s)) {
            return Some(Err(models_http_error(&self.shown, status)));
        }
        let names = model_ids(body.as_bytes());
        Some(if names.is_empty() { Err(models_none(&self.shown)) } else { Ok(names) })
    }

    /// Stops the request; its answer is never read.
    pub fn cancel(&mut self) {
        if let Some(mut call) = self.call.take() {
            call.cancel();
        }
        self.early = None;
    }
}

impl Drop for ModelList {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Names one refresh, so its caller can collect the outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ticket(u64);

/// How a refresh ended (iTerm2's `(count, failed)` completion): the models the cache holds for
/// the server after it, and for a transport failure the text the names path shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub count: usize,
    pub failed: bool,
    pub error: Option<String>,
}

/// One server's cached state (`OC:29-42`).
struct Entry {
    endpoint: String,
    headers: Vec<(String, String)>,
    models: Vec<Model>,
    have_succeeded: bool,
    /// None for a snapshot restored from the file, which is due at once.
    last_attempt: Option<Instant>,
    failures: u32,
    empties: u32,
}

/// Where a running refresh is.
enum Stage {
    Tags(Box<dyn Call>),
    /// The tags answer, the models still to ask about, and the `/api/show` calls out (at most
    /// `SHOW_WORKERS`), by model index.
    Show { found: Vec<Found>, waiting: VecDeque<usize>, calls: Vec<(usize, Box<dyn Call>)> },
}

/// A refresh in flight, and the tickets waiting on it (none for an automatic one).
struct Run {
    endpoint: String,
    headers: Vec<(String, String)>,
    tickets: Vec<Ticket>,
    stage: Stage,
    /// The options it started with, which its `/api/show` calls reuse.
    options: Options,
}

/// What a finished run found: the models, or a failure with the names path's text.
type Fetched = Result<Vec<Found>, Option<String>>;

/// The discovered models of every server Termurion asked, by bucket (`OC:22-125`). At most one
/// refresh runs per bucket; another request joins it. Refreshes run on the loop's ticks: a
/// configured server is asked when first seen, 300 s after a healthy answer, and 5 s after a
/// failure, up to `MAX_RETRIES` automatic retries; after those, a read of its models asks again.
#[derive(Default)]
pub struct Cache {
    entries: BTreeMap<String, Entry>,
    running: BTreeMap<String, Run>,
    done: HashMap<Ticket, Outcome>,
    next_ticket: u64,
    /// The cache file; None keeps everything in memory.
    path: Option<PathBuf>,
    /// The buckets the last tick's configurations name; None before the first tick.
    configured: Option<BTreeSet<String>>,
    /// Buckets restored from the file, dropped at the first tick unless configured.
    restored: BTreeSet<String>,
    /// The proxy discovery goes through: the AI proxy setting, as the App last read it.
    proxy: Proxy,
}

/// The options of a discovery request: the idle timeout and the proxy the AI requests use (the
/// `aiProxy` setting), so discovery works behind a required proxy as chat does (QA F-093).
fn options_with(proxy: &Proxy) -> Options {
    Options { idle: TIMEOUT, proxy: proxy.clone() }
}

/// A transport error's own text: iTerm2 shows URLSession's `localizedDescription` bare, and
/// ignores the status (`OD:234-250`). None for an answer that arrived (whatever its status),
/// which is parsed.
fn transport_failure(error: &Option<String>) -> Option<String> {
    let e = error.as_deref()?;
    let status = e.strip_prefix("HTTP request failed with status ").and_then(|r| r.strip_suffix('.')).is_some_and(|n| n.parse::<u32>().is_ok());
    if status {
        return None;
    }
    Some(e.strip_prefix(&ai_transport::transport_error("")).unwrap_or(e).to_string())
}

/// The last event of a call once it ended; None while it runs.
fn poll(call: &mut dyn Call) -> Option<(String, Option<String>)> {
    while let Some(ev) = call.try_event() {
        if let HttpEvent::Done { body, error } = ev {
            return Some((body, error));
        }
    }
    None
}

/// Starts `/api/show` calls for waiting models until `SHOW_WORKERS` are out.
fn ask_more(endpoint: &str, headers: &[(String, String)], found: &[Found], waiting: &mut VecDeque<usize>, calls: &mut Vec<(usize, Box<dyn Call>)>, transport: &dyn Transport, options: &Options, notify: &Notify) {
    let Ok(url) = show_url(endpoint) else {
        waiting.clear();
        return;
    };
    while calls.len() < SHOW_WORKERS {
        let Some(i) = waiting.pop_front() else { return };
        let headers = ai_policy::merged_headers(&[("Content-Type".to_string(), "application/json".to_string())], headers);
        let body = serde_json::json!({ "model": found[i].name }).to_string().into_bytes();
        calls.push((i, transport.start(HttpRequest { method: "POST", url: url.clone(), headers, body, stream: false }, options.clone(), notify.clone())));
    }
}

impl Cache {
    /// The cache seeded from the file at `path` (a missing or unreadable file seeds nothing);
    /// later `save`s write there (`OC:412-486`). Restored models answer at once and are due
    /// for a refresh.
    /// Sets the proxy later requests go through: the AI proxy setting (`aiProxy`).
    pub fn set_proxy(&mut self, proxy: Proxy) {
        self.proxy = proxy;
    }

    pub fn load(path: &Path) -> Cache {
        let mut c = Cache { path: Some(path.to_path_buf()), ..Cache::default() };
        let Ok(text) = std::fs::read(path) else { return c };
        let Ok(Value::Object(mut root)) = serde_json::from_slice::<Value>(&text) else { return c };
        let Some(Value::Object(buckets)) = root.remove(PERSIST_KEY) else { return c };
        for (bucket, value) in buckets {
            let (endpoint, list) = match &value {
                Value::Object(o) => match (o.get("endpoint").and_then(Value::as_str), o.get("models").and_then(Value::as_array)) {
                    (Some(e), Some(l)) => (e.to_string(), l.clone()),
                    _ => continue,
                },
                // Written before buckets existed: keyed by the endpoint, the list itself.
                Value::Array(l) => (bucket.clone(), l.clone()),
                _ => continue,
            };
            let models = list.iter().filter_map(|d| restored_model(d, &endpoint)).collect();
            c.entries.insert(bucket.clone(), Entry { endpoint, headers: Vec::new(), models, have_succeeded: true, last_attempt: None, failures: 0, empties: 0 });
            c.restored.insert(bucket);
        }
        c
    }

    /// Writes the models of the configured servers that answered (`OC:443-453`, `OC:488-496`);
    /// nothing before the first tick has named the configured servers. A failed write is not
    /// shown: the file only saves a refresh at the next launch.
    pub fn save(&self) {
        let (Some(path), Some(configured)) = (&self.path, &self.configured) else { return };
        let mut buckets = serde_json::Map::new();
        for (bucket, e) in self.entries.iter().filter(|(b, e)| e.have_succeeded && configured.contains(*b)) {
            let models: Vec<Value> = e.models.iter().map(persisted_model).collect();
            buckets.insert(bucket.clone(), serde_json::json!({ "endpoint": e.endpoint, "models": models }));
        }
        let mut root = serde_json::Map::new();
        root.insert(PERSIST_KEY.to_string(), Value::Object(buckets));
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, Value::Object(root).to_string());
    }

    /// The cached models of one server (`OC:175-181`), without asking it.
    pub fn models(&self, endpoint: &str, headers: &[(String, String)]) -> Vec<Model> {
        self.entries.get(&bucket_key(endpoint, headers)).map(|e| e.models.clone()).unwrap_or_default()
    }

    /// The cached models of these configurations, for model resolution.
    pub fn discovered(&self, configs: &[(String, Vec<(String, String)>)]) -> Discovered {
        let servers = configs
            .iter()
            .filter_map(|(endpoint, headers)| {
                let e = self.entries.get(&bucket_key(endpoint, headers))?;
                Some(Server { endpoint: endpoint.clone(), headers: headers.clone(), models: e.models.clone() })
            })
            .collect();
        Discovered { servers }
    }

    /// Every server asked this session, configured or only probed from the editor (the
    /// editor's popups read a URL that is not saved yet, `OC:172-181`).
    pub fn all(&self) -> Discovered {
        let servers = self.entries.values().map(|e| Server { endpoint: e.endpoint.clone(), headers: e.headers.clone(), models: e.models.clone() }).collect();
        Discovered { servers }
    }

    fn ticket(&mut self) -> Ticket {
        self.next_ticket += 1;
        Ticket(self.next_ticket)
    }

    /// Asks a server now (`OC:187-260`) and names the answer's ticket. A request while one runs
    /// for the same server joins it, so a background refresh never swallows the person's.
    /// `force` is iTerm2's flag for a person's request; since a join always reports the
    /// running refresh's answer, both kinds behave alike here.
    pub fn refresh(&mut self, endpoint: &str, headers: &[(String, String)], force: bool, transport: &dyn Transport, notify: Notify) -> Ticket {
        let _ = force;
        let t = self.ticket();
        self.start(endpoint, headers, Some(t), transport, notify, None);
        t
    }

    /// Starts a refresh of a server unless one runs, which the ticket joins. `now` stamps an
    /// immediate failure; None stamps it at the next tick's time (a direct `refresh`).
    fn start(&mut self, endpoint: &str, headers: &[(String, String)], ticket: Option<Ticket>, transport: &dyn Transport, notify: Notify, now: Option<Instant>) {
        let bucket = bucket_key(endpoint, headers);
        if let Some(run) = self.running.get_mut(&bucket) {
            run.tickets.extend(ticket);
            return;
        }
        let tickets: Vec<Ticket> = ticket.into_iter().collect();
        let url = match tags_url(endpoint) {
            Ok(url) => url,
            Err(e) => {
                self.finish(&bucket, endpoint, headers, &tickets, Err(Some(e)), now.unwrap_or_else(Instant::now));
                return;
            }
        };
        let request = HttpRequest { method: "GET", url, headers: ai_policy::merged_headers(&[], headers), body: Vec::new(), stream: false };
        let options = options_with(&self.proxy);
        let call = transport.start(request, options.clone(), notify);
        self.running.insert(bucket, Run { endpoint: endpoint.to_string(), headers: headers.to_vec(), tickets, stage: Stage::Tags(call), options });
    }

    /// Advances every running refresh and starts the configured servers that are due (the
    /// default endpoint and every dynamic entry, `configs`). True when any server's models
    /// changed, which the App answers by redrawing the pickers and saving.
    pub fn tick(&mut self, now: Instant, transport: &dyn Transport, configs: &[(String, Vec<(String, String)>)], notify: Notify) -> bool {
        let configured: BTreeSet<String> = configs.iter().map(|(e, h)| bucket_key(e, h)).collect();
        // The file keeps no header values: a restored bucket learns them from its configuration.
        for (endpoint, headers) in configs {
            if let Some(e) = self.entries.get_mut(&bucket_key(endpoint, headers)) {
                e.headers = headers.clone();
            }
        }
        for bucket in std::mem::take(&mut self.restored) {
            if !configured.contains(&bucket) && !self.running.contains_key(&bucket) {
                self.entries.remove(&bucket);
            }
        }
        self.configured = Some(configured);
        let mut changed = false;
        let buckets: Vec<String> = self.running.keys().cloned().collect();
        for bucket in buckets {
            changed |= self.advance(&bucket, transport, &notify, now);
        }
        for (endpoint, headers) in configs {
            let bucket = bucket_key(endpoint, headers);
            if !self.running.contains_key(&bucket) && self.due_at(&bucket, now).is_some_and(|at| at <= now) {
                self.start(endpoint, headers, None, transport, notify.clone(), Some(now));
            }
        }
        changed
    }

    /// A read of the models (`models(forEndpoint:)`, `OC:158-170`): every configured server
    /// whose models are stale is asked again now, whatever the automatic retry count, so a
    /// server that starts late is found at the next use. The App calls it wherever models are
    /// read: model resolution and the settings window's frames.
    pub fn wanted(&mut self, now: Instant, transport: &dyn Transport, configs: &[(String, Vec<(String, String)>)], notify: Notify) {
        for (endpoint, headers) in configs {
            let bucket = bucket_key(endpoint, headers);
            if !self.running.contains_key(&bucket) && self.stale_at(&bucket, now) <= now {
                self.start(endpoint, headers, None, transport, notify.clone(), Some(now));
            }
        }
    }

    /// When a server's models go stale (`shouldRefreshLocked`, `OC:144-156`): at once when never
    /// asked or only restored, else after the healthy or retry interval.
    fn stale_at(&self, bucket: &str, now: Instant) -> Instant {
        let Some(e) = self.entries.get(bucket) else { return now };
        let Some(last) = e.last_attempt else { return now };
        let healthy = e.have_succeeded && e.failures == 0;
        last + if healthy { HEALTHY_TTL } else { RETRY_TTL }
    }

    /// When a server not being asked is due by itself: when it goes stale, but never once the
    /// automatic retries ran out (`OC:357-358`); a read (`wanted`) still asks it then.
    fn due_at(&self, bucket: &str, now: Instant) -> Option<Instant> {
        if self.entries.get(bucket).is_some_and(|e| e.failures > MAX_RETRIES) {
            return None;
        }
        Some(self.stale_at(bucket, now))
    }

    /// Polls one running refresh; true when it finished and changed the models.
    fn advance(&mut self, bucket: &str, transport: &dyn Transport, notify: &Notify, now: Instant) -> bool {
        let Some(mut run) = self.running.remove(bucket) else { return false };
        let result: Option<Fetched> = match &mut run.stage {
            Stage::Tags(call) => match poll(call.as_mut()) {
                None => None,
                Some((body, error)) => {
                    if let Some(bare) = transport_failure(&error) {
                        let host = tags_url(&run.endpoint).ok().and_then(|u| ai_policy::url_parts(&u).map(|p| p.host)).unwrap_or_else(|| "the server".to_string());
                        Some(Err(Some(unreachable(&host, &bare))))
                    } else {
                        match parse_tags(body.as_bytes()) {
                            Err(_) => Some(Err(None)),
                            Ok(found) => {
                                let complete = fully_described(body.as_bytes());
                                let waiting: VecDeque<usize> = if show_url(&run.endpoint).is_ok() {
                                    found.iter().enumerate().filter(|(_, f)| !complete.contains(&f.name)).map(|(i, _)| i).collect()
                                } else {
                                    VecDeque::new()
                                };
                                if waiting.is_empty() {
                                    Some(Ok(found))
                                } else {
                                    let (mut waiting, mut calls) = (waiting, Vec::new());
                                    ask_more(&run.endpoint, &run.headers, &found, &mut waiting, &mut calls, transport, &run.options, notify);
                                    run.stage = Stage::Show { found, waiting, calls };
                                    None
                                }
                            }
                        }
                    }
                }
            },
            Stage::Show { found, waiting, calls } => {
                // A failed /api/show keeps what the tags said (`OD:295-326`).
                calls.retain_mut(|(i, call)| match poll(call.as_mut()) {
                    None => true,
                    Some((body, error)) => {
                        if transport_failure(&error).is_none() {
                            let (caps, context) = parse_show(body.as_bytes());
                            if let Some(caps) = caps {
                                found[*i].capabilities = Some(caps);
                            }
                            if let Some(n) = context.filter(|n| *n > 0) {
                                found[*i].context = n;
                            }
                        }
                        false
                    }
                });
                ask_more(&run.endpoint, &run.headers, found, waiting, calls, transport, &run.options, notify);
                calls.is_empty().then(|| Ok(std::mem::take(found)))
            }
        };
        match result {
            None => {
                self.running.insert(bucket.to_string(), run);
                false
            }
            Some(fetched) => self.finish(bucket, &run.endpoint, &run.headers, &run.tickets, fetched, now),
        }
    }

    /// Records a finished refresh (`OC:281-389`, one fetch per round here) and answers its
    /// tickets. A server that had models and answers an empty list keeps them, as a soft
    /// failure, until the `EMPTY_STREAK`th empty list in a row. True when the models changed.
    fn finish(&mut self, bucket: &str, endpoint: &str, headers: &[(String, String)], tickets: &[Ticket], fetched: Fetched, now: Instant) -> bool {
        let e = self.entries.entry(bucket.to_string()).or_insert_with(|| Entry {
            endpoint: endpoint.to_string(),
            headers: headers.to_vec(),
            models: Vec::new(),
            have_succeeded: false,
            last_attempt: None,
            failures: 0,
            empties: 0,
        });
        e.endpoint = endpoint.to_string();
        e.headers = headers.to_vec();
        e.last_attempt = Some(now);
        let result = fetched.as_ref().ok().map(|found| found.iter().map(|f| to_model(f, endpoint)).collect::<Vec<Model>>());
        let suspicious = result.as_ref().is_some_and(|r| r.is_empty()) && e.have_succeeded && !e.models.is_empty();
        let accept_empty = suspicious && e.empties + 1 >= EMPTY_STREAK;
        let soft = suspicious && !accept_empty;
        let mut changed = false;
        match result {
            Some(models) if !soft => {
                changed = !e.have_succeeded || e.models != models;
                e.models = models;
                e.have_succeeded = true;
                e.failures = 0;
                e.empties = 0;
            }
            _ => {
                e.empties = if soft { e.empties + 1 } else { 0 };
                e.failures += 1;
            }
        }
        let succeeded = fetched.is_ok();
        let outcome = Outcome { count: if succeeded { e.models.len() } else { 0 }, failed: !succeeded, error: fetched.err().flatten() };
        for t in tickets {
            self.done.insert(*t, outcome.clone());
        }
        changed
    }

    /// A refresh's outcome once it finished, taken once.
    pub fn finished(&mut self, t: Ticket) -> Option<Outcome> {
        self.done.remove(&t)
    }

    /// When the next automatic refresh of a configured server is due (running refreshes wake the
    /// loop through their `notify`); None when none will start by itself.
    pub fn next_due(&self, now: Instant) -> Option<Instant> {
        self.configured.as_ref()?.iter().filter(|b| !self.running.contains_key(*b)).filter_map(|b| self.due_at(b, now)).min()
    }
}

/// iTerm2's persisted features, in its order (`OC:498-503`).
const PERSISTED_FEATURES: [(Feature, &str); 4] =
    [(Feature::Streaming, "streaming"), (Feature::FunctionCalling, "functionCalling"), (Feature::ConfigurableThinking, "configurableThinking"), (Feature::Vision, "vision")];

fn persisted_model(m: &Model) -> Value {
    let features: Vec<&str> = PERSISTED_FEATURES.iter().filter(|(f, _)| m.features.contains(f)).map(|(_, n)| *n).collect();
    serde_json::json!({ "name": m.name, "ctx": m.context_window_tokens, "features": features })
}

fn restored_model(d: &Value, endpoint: &str) -> Option<Model> {
    let name = d.get("name")?.as_str()?.to_string();
    let context = d.get("ctx").and_then(Value::as_i64).unwrap_or(DEFAULT_CONTEXT);
    let names: HashSet<&str> = d.get("features").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let mut m = to_model(&Found { name, context, capabilities: None }, endpoint);
    m.features = PERSISTED_FEATURES.iter().filter(|(_, n)| names.contains(n)).map(|(f, _)| *f).collect();
    Some(m)
}

/// The cache file, `%APPDATA%\Termurion\ollama-models.json` beside `settings.toml` (Decision 8).
pub fn default_path() -> PathBuf {
    crate::globals::default_path().with_file_name("ollama-models.json")
}

/// The servers discovery keeps current (`MD:415-428`): the built-in Ollama vendor's default
/// endpoint without headers, then every dynamic entry with a URL, with its headers.
pub fn configs(g: &Globals) -> Vec<(String, Vec<(String, String)>)> {
    let mut out = vec![(OLLAMA_ENDPOINT.to_string(), Vec::new())];
    out.extend(ai_models::read(g).into_iter().filter(|m| m.dynamic_models && !m.url.is_empty()).map(|m| (m.url, m.custom_headers)));
    out
}

/// What the Ollama probe sheet does with the answer (`G:3055-3104`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// The server answered: the Ollama vendor stays the default.
    Keep,
    /// Cancelled: the prior default comes back silently.
    Restore,
    /// Unreachable: the prior default comes back and this is shown under `UNREACHABLE_TITLE`.
    RestoreAndTell(String),
}

pub fn probe_outcome(o: &Outcome, canceled: bool) -> Probe {
    if canceled {
        Probe::Restore
    } else if o.failed {
        Probe::RestoreAndTell(unreachable_body(OLLAMA_ENDPOINT))
    } else {
        Probe::Keep
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;
    use crate::ai_catalog::Feature;
    use crate::ai_models::OLLAMA_ENDPOINT;
    use crate::ai_settings::{Api, Vendor};
    use crate::ai_transport::{options_from, Options, Proxy, Recorded, Reply};
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use toml::{Table, Value};

    const TAGS: &[u8] = br#"{"models":[{"name":"llama3.3","details":{"context_length":131072},"capabilities":["completion","tools"]},{"name":"qwen3:8b"}]}"#;
    /// Every model fully described, so no /api/show follows.
    const TAGS_FULL: &[u8] = br#"{"models":[{"name":"llama3.3","details":{"context_length":131072},"capabilities":["tools"]},{"name":"phi4","details":{"context_length":16384},"capabilities":["vision","thinking"]}]}"#;
    const SHOW: &[u8] = br#"{"capabilities":["completion","thinking"],"model_info":{"general.architecture":"qwen3","qwen3.context_length":40960}}"#;
    const EMPTY: &[u8] = br#"{"models":[]}"#;
    const GPU: &str = "http://gpu.test:11434/api/chat";

    fn noop() -> Notify {
        Arc::new(|| {})
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    /// Ticks until the refresh behind `t` finishes.
    fn run(c: &mut Cache, transport: &dyn Transport, t: Ticket) -> Outcome {
        for _ in 0..10 {
            c.tick(Instant::now(), transport, &[], noop());
            if let Some(o) = c.finished(t) {
                return o;
            }
        }
        panic!("the refresh never finished");
    }

    fn refreshed(replies: Vec<Reply>, endpoint: &str, headers: &[(String, String)]) -> (Cache, Recorded, Outcome) {
        let rec = Recorded::new(replies);
        let mut c = Cache::default();
        let t = c.refresh(endpoint, headers, true, &rec, noop());
        let o = run(&mut c, &rec, t);
        (c, rec, o)
    }

    fn names_of(models: &[Model]) -> Vec<&str> {
        models.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn tags_urls_follow_iterm2() {
        for (endpoint, expected) in [
            ("http://localhost:11434/api/chat", "http://localhost:11434/api/tags"),
            ("https://h.test/proxy/v1/chat/completions", "https://h.test/proxy/api/tags"),
            ("https://h.test/p/api/generate", "https://h.test/p/api/tags"),
            ("http://h:1/v1/completions", "http://h:1/api/tags"),
            ("http://h:1/weird", "http://h:1/api/tags"),
            ("http://h:1", "http://h:1/api/tags"),
            ("localhost:11434", "http://localhost:11434/api/tags"),
            ("http://[::1]:11434/api/chat", "http://[::1]:11434/api/tags"),
            ("http://u:p@h:1/api/chat", "http://u:p@h:1/api/tags"),
        ] {
            assert_eq!(tags_url(endpoint).as_deref(), Ok(expected), "{endpoint}");
            assert_eq!(show_url(endpoint).as_deref(), Ok(expected.replace("/api/tags", "/api/show").as_str()), "{endpoint}");
        }
        assert_eq!(tags_url(""), Err("Could not derive an /api/tags URL from \u{201c}\u{201d}.".to_string()));
        assert_eq!(show_url("http://"), Err(no_tags_url("http://")));
        assert_eq!(server_label("http://h.test:8080/api/chat"), "http://h.test:8080");
        assert_eq!(server_label("http://[::1]:11434/api/chat"), "http://[::1]:11434");
        assert_eq!(server_label("localhost:11434"), "http://localhost:11434");
        assert_eq!(server_label("https://h.test/v1/chat/completions"), "https://h.test");
        assert_eq!(server_label("http://u:p@h:1/api/chat"), "http://h:1", "the label names the server, not the credentials");
        assert_eq!(server_label(""), "");
    }

    #[test]
    fn tags_and_show_follow_iterm2() {
        let found = parse_tags(br#"{"models":[{"name":"llama3.3","details":{"context_length":131072},"capabilities":["completion","tools"]},{"name":"qwen3:8b"},{"bad":1}]}"#).expect("parses");
        assert_eq!(
            found,
            [
                Found { name: "llama3.3".into(), context: 131072, capabilities: Some(strings(&["completion", "tools"])) },
                Found { name: "qwen3:8b".into(), context: 32768, capabilities: None },
            ]
        );
        assert!(parse_tags(b"<html>404</html>").is_err());
        assert!(parse_tags(br#"{"other":[]}"#).is_err());
        assert_eq!(parse_tags(EMPTY), Ok(Vec::new()));

        let show = br#"{"capabilities":["tools","thinking","vision"],"model_info":{"general.architecture":"llama","llama.context_length":8192,"clip.context_length":999}}"#;
        assert_eq!(parse_show(show), (Some(strings(&["tools", "thinking", "vision"])), Some(8192)));
        let no_arch = br#"{"model_info":{"a.context_length":4096,"b.context_length":8192,"clip.context_length":999999,"mmproj.context_length":999999,"x.vision.context_length":999999}}"#;
        assert_eq!(parse_show(no_arch), (None, Some(8192)));
        assert_eq!(parse_show(br#"{"capabilities":[]}"#), (Some(Vec::new()), None), "an empty list is authoritative");
        assert_eq!(parse_show(b"nope"), (None, None));

        let m = to_model(&Found { name: "q".into(), context: 8192, capabilities: Some(strings(&["tools", "thinking", "vision", "completion"])) }, GPU);
        assert_eq!((m.name.as_str(), m.url.as_str(), m.api, m.vendor), ("q", GPU, Api::Llama, Vendor::Llama));
        assert_eq!((m.context_window_tokens, m.max_response_tokens), (8192, 8192));
        assert_eq!(m.features, BTreeSet::from([Feature::Streaming, Feature::FunctionCalling, Feature::ConfigurableThinking, Feature::Vision]));
        let bare = to_model(&Found { name: "b".into(), context: 32768, capabilities: None }, GPU);
        assert_eq!(bare.features, BTreeSet::from([Feature::Streaming]));
    }

    #[test]
    fn discovery_flow_follows_iterm2() {
        let (c, rec, o) = refreshed(vec![Reply::status(200, TAGS), Reply::status(200, SHOW)], OLLAMA_ENDPOINT, &[]);
        assert_eq!(o, Outcome { count: 2, failed: false, error: None });
        let reqs = rec.requests();
        assert_eq!(reqs.len(), 2, "only the model lacking a context or capabilities is shown");
        assert_eq!((reqs[0].method, reqs[0].url.as_str(), reqs[0].stream), ("GET", "http://localhost:11434/api/tags", false));
        assert!(reqs[0].headers.is_empty(), "no auth header");
        assert!(reqs[0].body.is_empty());
        assert_eq!((reqs[1].method, reqs[1].url.as_str()), ("POST", "http://localhost:11434/api/show"));
        assert_eq!(reqs[1].headers, pairs(&[("Content-Type", "application/json")]));
        assert_eq!(reqs[1].body, br#"{"model":"qwen3:8b"}"#);
        assert!(rec.options().iter().all(|o| *o == Options { idle: TIMEOUT, proxy: Proxy::System }));
        let ms = c.models(OLLAMA_ENDPOINT, &[]);
        assert_eq!(names_of(&ms), ["llama3.3", "qwen3:8b"]);
        assert_eq!((ms[0].context_window_tokens, ms[0].features.clone()), (131072, BTreeSet::from([Feature::Streaming, Feature::FunctionCalling])));
        assert_eq!((ms[1].context_window_tokens, ms[1].features.clone()), (40960, BTreeSet::from([Feature::Streaming, Feature::ConfigurableThinking])));

        // A dynamic entry's headers go on both requests.
        let auth = pairs(&[("Authorization", "Bearer t")]);
        let (c, rec, o) = refreshed(vec![Reply::status(200, TAGS), Reply::status(200, SHOW)], GPU, &auth);
        assert_eq!(o.count, 2);
        let reqs = rec.requests();
        assert_eq!(reqs[0].url, "http://gpu.test:11434/api/tags");
        assert_eq!(reqs[0].headers, auth);
        assert_eq!(reqs[1].headers, pairs(&[("Content-Type", "application/json"), ("Authorization", "Bearer t")]));
        assert_eq!(c.models(GPU, &auth).len(), 2);
        assert!(c.models(GPU, &[]).is_empty(), "another header set is another bucket");

        // A failed /api/show keeps what the tags said.
        let (c, _, o) = refreshed(vec![Reply::status(200, TAGS), Reply::failed("The request timed out.")], OLLAMA_ENDPOINT, &[]);
        assert_eq!(o.count, 2);
        let q = &c.models(OLLAMA_ENDPOINT, &[])[1];
        assert_eq!((q.context_window_tokens, q.features.clone()), (32768, BTreeSet::from([Feature::Streaming])));

        // Transport failures read as iTerm2's URLSession error, without the transport prefix.
        let (_, _, o) = refreshed(vec![Reply::failed("Could not connect to the server.")], OLLAMA_ENDPOINT, &[]);
        assert_eq!(o, Outcome { count: 0, failed: true, error: Some("Could not reach the server at localhost to list its models: Could not connect to the server.".into()) });
        // The status is never checked: a 401 with a list is a success, a 404 page a failure.
        let (_, _, o) = refreshed(vec![Reply::status(401, EMPTY)], OLLAMA_ENDPOINT, &[]);
        assert_eq!(o, Outcome { count: 0, failed: false, error: None });
        let (_, _, o) = refreshed(vec![Reply::status(404, b"<html>404 page not found</html>")], OLLAMA_ENDPOINT, &[]);
        assert_eq!((o.count, o.failed), (0, true));
        let (_, _, o) = refreshed(vec![Reply::status(200, EMPTY)], OLLAMA_ENDPOINT, &[]);
        assert_eq!(o, Outcome { count: 0, failed: false, error: None });
        // A URL that yields no /api/tags URL sends nothing.
        let (_, rec, o) = refreshed(Vec::new(), "", &[]);
        assert_eq!(o, Outcome { count: 0, failed: true, error: Some(no_tags_url("")) });
        assert!(rec.requests().is_empty());

        // The names path (single-model Fetch Models).
        assert_eq!(names(TAGS), Ok(strings(&["llama3.3", "qwen3:8b"])));
        for body in [EMPTY, b"".as_slice(), b"<html>".as_slice()] {
            assert_eq!(names(body), Err("No installed models were found on the Ollama server.".to_string()));
        }
        assert_eq!(NO_RESPONSE, "Ollama returned no response.");
        let ok = Outcome { count: 2, failed: false, error: None };
        assert_eq!(fetched_names(&ok, &strings(&["a", "b"])), Ok(strings(&["a", "b"])));
        assert_eq!(fetched_names(&Outcome { count: 0, failed: false, error: None }, &[]), Err(NO_MODELS.to_string()));
        assert_eq!(fetched_names(&Outcome { count: 0, failed: true, error: None }, &[]), Err(NO_MODELS.to_string()), "an unparseable body");
        assert_eq!(fetched_names(&Outcome { count: 0, failed: true, error: Some("E".into()) }, &[]), Err("E".to_string()));
    }

    /// Answers /api/tags with `models` names no model fully described, and each /api/show on
    /// its second poll, counting the calls out at once.
    struct Slow {
        models: usize,
        out: Arc<std::sync::atomic::AtomicUsize>,
        most: Arc<std::sync::atomic::AtomicUsize>,
        shown: Arc<std::sync::Mutex<Vec<String>>>,
    }

    struct SlowCall {
        body: Option<String>,
        polls: usize,
        out: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Call for SlowCall {
        fn try_event(&mut self) -> Option<HttpEvent> {
            self.polls += 1;
            if self.polls < 2 {
                return None;
            }
            let body = self.body.take()?;
            self.out.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            Some(HttpEvent::Done { body, error: None })
        }
        fn cancel(&mut self) {}
        fn finished(&self) -> bool {
            self.body.is_none()
        }
    }

    impl Transport for Slow {
        fn start_bounded(&self, request: HttpRequest, _: Options, _: crate::ai_transport::Bounds, _: Notify) -> Box<dyn Call> {
            use std::sync::atomic::Ordering::SeqCst;
            let body = if request.url.ends_with("/api/tags") {
                serde_json::json!({ "models": (0..self.models).map(|i| serde_json::json!({ "name": format!("m{i}") })).collect::<Vec<_>>() }).to_string()
            } else {
                let v: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                self.shown.lock().unwrap().push(v["model"].as_str().unwrap().to_string());
                String::from_utf8(SHOW.to_vec()).unwrap()
            };
            let now = self.out.fetch_add(1, SeqCst) + 1;
            self.most.fetch_max(now, SeqCst);
            Box::new(SlowCall { body: Some(body), polls: 0, out: self.out.clone() })
        }
    }

    #[test]
    fn show_calls_run_four_at_a_time() {
        let slow = Slow { models: 50, out: Arc::default(), most: Arc::default(), shown: Arc::default() };
        let mut c = Cache::default();
        let t = c.refresh(OLLAMA_ENDPOINT, &[], true, &slow, noop());
        let mut outcome = None;
        for _ in 0..1000 {
            c.tick(Instant::now(), &slow, &[], noop());
            outcome = c.finished(t);
            if outcome.is_some() {
                break;
            }
        }
        assert_eq!(outcome, Some(Outcome { count: 50, failed: false, error: None }));
        assert_eq!(slow.most.load(std::sync::atomic::Ordering::SeqCst), SHOW_WORKERS, "never more than four out, and four used");
        assert_eq!(SHOW_WORKERS, 4);
        let expected: Vec<String> = (0..50).map(|i| format!("m{i}")).collect();
        assert_eq!(*slow.shown.lock().unwrap(), expected, "every model asked about, in order");
        let ms = c.models(OLLAMA_ENDPOINT, &[]);
        assert_eq!(ms.len(), 50);
        assert!(ms.iter().all(|m| m.context_window_tokens == 40960), "every answer applied to its model");
    }

    /// Discovery used to bypass the AI proxy, so it failed behind a required one while chat worked:
    /// it goes where the AI requests go now, for the background refresh and the `/api/show` calls.
    #[test]
    fn discovery_goes_through_the_ai_proxy() {
        let _td = TempDir::new("ai-discovery-tes");
        let mut g = Globals::empty(&_td.file("x.toml"));
        g.set("AiProxy", Value::String("proxy.test:8080".into()));
        let t: Table = r#"v = [{name="d", url="https://gpu.test/api/chat", dynamicModels=true}]"#.parse().unwrap();
        g.set(crate::ai_settings::MANUAL_MODELS, t["v"].clone());
        let proxy = options_from(&g).proxy;
        assert_eq!(proxy, Proxy::HttpsOnly { host: "proxy.test".into(), port: 8080 });
        let rec = Recorded::new(vec![Reply::status(200, EMPTY), Reply::status(200, EMPTY)]);
        let mut c = Cache::default();
        c.set_proxy(proxy.clone());
        let now = Instant::now();
        for _ in 0..3 {
            c.tick(now, &rec, &configs(&g), noop());
        }
        let reqs = rec.requests();
        assert_eq!(reqs.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), ["http://localhost:11434/api/tags", "https://gpu.test/api/tags"]);
        assert_eq!(rec.options().len(), 2);
        assert!(rec.options().iter().all(|o| *o == Options { idle: TIMEOUT, proxy: proxy.clone() }), "{:?}", rec.options());
        // Without the setting nothing changes: the system's proxy.
        let rec = Recorded::new(vec![Reply::status(200, TAGS_FULL)]);
        let mut c = Cache::default();
        let t = c.refresh(OLLAMA_ENDPOINT, &[], true, &rec, noop());
        assert_eq!(run(&mut c, &rec, t).failed, false);
        assert!(rec.options().iter().all(|o| o.proxy == Proxy::System));
        // The /api/show calls go the same way.
        let rec = Recorded::new(vec![Reply::status(200, TAGS), Reply::status(200, SHOW), Reply::status(200, SHOW)]);
        let mut c = Cache::default();
        c.set_proxy(proxy.clone());
        let t = c.refresh(OLLAMA_ENDPOINT, &[], true, &rec, noop());
        run(&mut c, &rec, t);
        assert!(rec.requests().len() >= 2 && rec.options().iter().all(|o| o.proxy == proxy));
    }

    fn list(endpoint: &str, api: Api, key: Option<&str>, headers: &[(&str, &str)]) -> ListRequest {
        ListRequest { endpoint: endpoint.into(), api, headers: pairs(headers), key: key.map(|k| ListKey(k.into())) }
    }

    fn url_of(endpoint: &str, api: Api) -> Option<String> {
        models_url(endpoint, api)
    }

    #[test]
    fn fetch_models_lists_openai_and_anthropic_compatible_servers() {
        use Api::*;
        // The listing is beside the endpoint chat posts to.
        for (endpoint, api, want) in [
            ("http://localhost:1234/v1/chat/completions", ChatCompletions, "http://localhost:1234/v1/models"),
            ("http://10.20.20.100:8000/v1/messages", ChatCompletions, "http://10.20.20.100:8000/v1/models"),
            ("http://localhost:8000/v1/completions", ChatCompletions, "http://localhost:8000/v1/models"),
            ("https://api.openai.com/v1/responses", Responses, "https://api.openai.com/v1/models"),
            ("http://10.20.20.100:8000/v1/", ChatCompletions, "http://10.20.20.100:8000/v1/models"),
            ("http://10.20.20.100:8000/v1", ChatCompletions, "http://10.20.20.100:8000/v1/models"),
            ("http://localhost:8000/v1/models", ChatCompletions, "http://localhost:8000/v1/models"),
            ("http://localhost:8000/v1/models/", ChatCompletions, "http://localhost:8000/v1/models"),
            ("http://localhost:8000", ChatCompletions, "http://localhost:8000/v1/models"),
            ("http://localhost:8000/", ChatCompletions, "http://localhost:8000/v1/models"),
            ("localhost:8000", ChatCompletions, "http://localhost:8000/v1/models"),
            ("https://openrouter.ai/api/v1/chat/completions", ChatCompletions, "https://openrouter.ai/api/v1/models"),
            ("https://api.z.ai/api/paas/v4/chat/completions", ChatCompletions, "https://api.z.ai/api/paas/v4/models"),
            ("https://api.deepseek.com/chat/completions", DeepSeek, "https://api.deepseek.com/models"),
            ("https://api.z.ai/api/anthropic", Anthropic, "https://api.z.ai/api/anthropic/v1/models?limit=1000"),
            ("https://api.moonshot.ai/anthropic/", Anthropic, "https://api.moonshot.ai/anthropic/v1/models?limit=1000"),
            ("https://host/anthropic", ChatCompletions, "https://host/anthropic/models"),
            ("https://host/v1beta", ChatCompletions, "https://host/v1beta/models"),
            ("https://generativelanguage.googleapis.com/v1beta/openai/", ChatCompletions, "https://generativelanguage.googleapis.com/v1beta/openai/models"),
            ("http://user:pass@host:8000/v1/chat/completions", ChatCompletions, "http://user:pass@host:8000/v1/models"),
            ("http://[::1]:8000/v1/chat/completions", ChatCompletions, "http://[::1]:8000/v1/models"),
            ("https://host/v1/chat/completions?api-version=1", ChatCompletions, "https://host/v1/models?api-version=1"),
            // Anthropic pages at 20, so its listing asks for the biggest page unless the URL set one.
            ("https://api.anthropic.com/v1/messages", Anthropic, "https://api.anthropic.com/v1/models?limit=1000"),
            ("https://gateway.example.com/v1/messages?tenant=a", Anthropic, "https://gateway.example.com/v1/models?tenant=a&limit=1000"),
            ("https://gateway.example.com/v1/messages?limit=50", Anthropic, "https://gateway.example.com/v1/models?limit=50"),
        ] {
            assert_eq!(url_of(endpoint, api).as_deref(), Some(want), "{endpoint}");
        }
        assert_eq!(url_of("http://localhost:8000/v1/chat/completions", ChatCompletions).as_deref(), Some("http://localhost:8000/v1/models"), "OpenAI-style adds no limit");
        // A model in the path names one model, not a server; and text that is no URL lists nothing.
        for endpoint in ["https://host/openai/deployments/{{MODEL}}/chat/completions", "", "not a url"] {
            assert_eq!(url_of(endpoint, ChatCompletions), None, "{endpoint:?}");
        }
        for api in [Llama, Gemini, AppleIntelligence] {
            assert!(!lists_models(api), "{api:?}: Ollama has its own lister, Gemini and Apple none");
            assert_eq!(url_of("http://localhost:8000/v1", api), None);
        }
        for api in [ChatCompletions, Completions, Responses, EarlyO1, DeepSeek, Anthropic] {
            assert!(lists_models(api), "{api:?}");
        }

        // The ids, in server order; one bad element does not hide the rest.
        assert_eq!(model_ids(br#"{"object":"list","data":[{"id":"b-model","object":"model"},{"id":"a-model","max_model_len":32768}]}"#), ["b-model", "a-model"]);
        assert_eq!(model_ids(br#"{"data":[{"id":"good"},{"name":"no-id"},{"id":""},{"id":7},"x",{"id":"also-good"}]}"#), ["good", "also-good"]);
        assert!(model_ids(br#"{"models":[]}"#).is_empty() && model_ids(b"<html>").is_empty() && model_ids(br#"{"data":"x"}"#).is_empty());

        // The request: a key rides in the header a chat request puts it in; custom headers win.
        let r = models_request(&list("https://openrouter.ai/api/v1/chat/completions", ChatCompletions, Some("sk-test"), &[("X-Extra", "1")])).unwrap();
        assert_eq!((r.method, r.url.as_str(), r.stream, r.body.is_empty()), ("GET", "https://openrouter.ai/api/v1/models", false, true));
        let header = |r: &HttpRequest, n: &str| r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
        assert_eq!(header(&r, "Authorization").as_deref(), Some("Bearer sk-test"));
        assert_eq!(header(&r, "X-Extra").as_deref(), Some("1"));
        let r = models_request(&list("https://api.anthropic.com/v1/messages", Anthropic, Some("sk-ant"), &[])).unwrap();
        assert_eq!((header(&r, "x-api-key").as_deref(), header(&r, "anthropic-version").as_deref(), header(&r, "Authorization")), (Some("sk-ant"), Some("2023-06-01"), None));
        let r = models_request(&list("https://gw.example/v1/", Anthropic, Some("sk-ant"), &[("x-api-key", "mine")])).unwrap();
        assert_eq!(header(&r, "x-api-key").as_deref(), Some("mine"), "a token the person set wins");
        // With no key only the custom headers go; Anthropic still names its version.
        let r = models_request(&list("http://10.20.20.100:8000/v1/", Anthropic, None, &[("Authorization", "Bearer local")])).unwrap();
        assert_eq!((header(&r, "Authorization").as_deref(), header(&r, "x-api-key"), header(&r, "anthropic-version").as_deref()), (Some("Bearer local"), None, Some("2023-06-01")));
        let r = models_request(&list("http://localhost:8000/v1", ChatCompletions, None, &[])).unwrap();
        assert!(r.headers.is_empty());
        // A bad header is skipped, never sent.
        let r = models_request(&list("http://localhost:8000/v1", ChatCompletions, None, &[("Bad Name", "x"), ("X-V", "a\nb"), ("X-Ok", "1")])).unwrap();
        assert_eq!(r.headers, pairs(&[("X-Ok", "1")]));
        assert_eq!(models_request(&list("not a url", ChatCompletions, None, &[])).unwrap_err(), "Could not work out where \u{201c}not a url\u{201d} lists its models.");

        // Errors never show a password or a query token.
        assert_eq!(display_url("http://user:secret@host:8000/v1/models?limit=1000&token=t"), "http://host:8000/v1/models");
        assert_eq!(display_url("http://[::1]:8000/v1/models"), "http://[::1]:8000/v1/models");
        assert_eq!(display_url("http://user:secret@127.0.0.1:8765/v1/models/{{MODEL}}:generate?token=abc"), "http://127.0.0.1:8765/v1/models/{{MODEL}}:generate");
        assert_eq!(display_url("not a url"), "not a url");
    }

    #[test]
    fn fetch_models_lists_each_model_once() {
        let body = br#"{"data":[{"id":"b"},{"id":"a"},{"id":"b"},{"id":"c"},{"id":"a"},{"id":"b"}]}"#;
        assert_eq!(model_ids(body), ["b", "a", "c"]);

        let rec = Recorded::new(vec![Reply::ok(&[body])]);
        let mut l = ModelList::start(&list("https://api.aimlapi.com/v1/chat/completions", Api::ChatCompletions, Some("sk-key"), &[]), &Proxy::System, &rec, noop());
        assert_eq!(l.poll(), Some(Ok(vec!["b".to_string(), "a".to_string(), "c".to_string()])));
    }

    /// The Fetch Models button's request end to end over a recorded transport, with iTerm2's errors.
    #[test]
    fn fetch_models_answers_and_errors_read_like_iterm2() {
        let ask = |reply: Reply, req: &ListRequest| {
            let rec = Recorded::new(vec![reply]);
            let mut l = ModelList::start(req, &Proxy::System, &rec, noop());
            (l.poll().expect("an answer"), rec)
        };
        let req = list("https://user:pw@gw.example/v1/chat/completions?token=t", Api::ChatCompletions, Some("sk-key"), &[]);
        let (answer, rec) = ask(Reply::ok(&[br#"{"data":[{"id":"m1"},{"id":"m2"}]}"#]), &req);
        assert_eq!(answer, Ok(vec!["m1".to_string(), "m2".to_string()]));
        assert_eq!(rec.requests().len(), 1);
        assert_eq!(rec.options(), [Options { idle: TIMEOUT, proxy: Proxy::System }], "ten seconds, then it gives up");
        assert_eq!(TIMEOUT, Duration::from_secs(10));
        // The shown URL has no userinfo and no query, so nothing secret reaches the screen.
        let shown = "https://gw.example/v1/models";
        assert_eq!(ask(Reply::status(401, b"{}"), &req).0, Err(format!("{shown} returned HTTP status 401. The server may not support listing models, or may need authentication.")));
        assert_eq!(ask(Reply::status(500, b""), &req).0, Err(models_http_error(shown, 500)));
        assert_eq!(ask(Reply::failed("The request timed out."), &req).0, Err(format!("Could not reach {shown} to list its models: The request timed out.")));
        assert_eq!(ask(Reply::ok(&[br#"{"data":[]}"#]), &req).0, Err(format!("{shown} did not list any models.")));
        assert_eq!(ask(Reply::ok(&[b"<html>"]), &req).0, Err(models_none(shown)));
        // A 2xx other than 200 is an answer.
        assert!(ask(Reply::status(201, br#"{"data":[{"id":"x"}]}"#), &req).0.is_ok());
        for text in [ask(Reply::status(401, b"{}"), &req).0.unwrap_err(), ask(Reply::failed("boom"), &req).0.unwrap_err()] {
            assert!(!text.contains("secret") && !text.contains("pw@") && !text.contains("token=") && !text.contains("sk-key"), "{text}");
        }
        // A URL that lists nothing is answered without a request.
        let rec = Recorded::new(vec![]);
        let mut l = ModelList::start(&list("", Api::ChatCompletions, None, &[]), &Proxy::System, &rec, noop());
        assert_eq!(l.poll(), Some(Err("Could not work out where \u{201c}\u{201d} lists its models.".to_string())));
        assert!(rec.requests().is_empty());
        // Through the AI proxy, and a stopped request is cancelled and never answers.
        let proxy = Proxy::HttpsOnly { host: "p.test".into(), port: 3128 };
        let rec = Recorded::new(vec![Reply::ok(&[br#"{"data":[{"id":"m"}]}"#])]);
        let mut l = ModelList::start(&req, &proxy, &rec, noop());
        assert_eq!(rec.options()[0].proxy, proxy);
        l.cancel();
        assert_eq!((l.poll(), rec.cancels()), (None, 1));
        let rec = Recorded::new(vec![Reply::ok(&[br#"{"data":[{"id":"m"}]}"#])]);
        drop(ModelList::start(&req, &Proxy::System, &rec, noop()));
        assert_eq!(rec.cancels(), 1, "closing the editor stops it");

        // Which key a listing carries: the one a chat request would, never prompted for.
        use crate::ai_settings::ManualKey;
        let model = |url: &str, key: ManualKey| {
            let mut m = crate::ai_model::fixture("gpt-4o", url, Api::ChatCompletions);
            m.credential = key;
            m
        };
        let asked = std::cell::RefCell::new(Vec::new());
        let mut stored = |v: Vendor| {
            asked.borrow_mut().push(v);
            Some(format!(" stored-{} \n", v.raw()))
        };
        let own_host = model("https://api.openai.com/v1/chat/completions", ManualKey::Automatic);
        assert_eq!(listing_key(&own_host, None, &mut stored), Some(ListKey("stored-2".into())), "trimmed");
        // OpenRouter gets no OpenAI key; a local server none either; None sends none.
        assert_eq!(listing_key(&model("https://openrouter.ai/api/v1/chat/completions", ManualKey::Automatic), None, &mut stored), None);
        assert_eq!(listing_key(&model("http://localhost:1234/v1/chat/completions", ManualKey::Automatic), None, &mut stored), None);
        assert_eq!(listing_key(&model("https://api.openai.com/v1/chat/completions", ManualKey::None), None, &mut stored), None);
        assert_eq!(*asked.borrow(), [Vendor::OpenAI], "the store is read only when a stored key is what would be sent");
        // A chosen vendor's key goes where the person chose; a model's own key is the typed one.
        assert_eq!(listing_key(&model("https://openrouter.ai/api/v1/chat/completions", ManualKey::Vendor(Vendor::XAI)), None, &mut stored), Some(ListKey("stored-6".into())));
        let own = model("https://gw.example/v1/chat/completions", ManualKey::Own);
        assert_eq!(listing_key(&own, Some("typed"), &mut stored), Some(ListKey("typed".into())));
        assert_eq!(listing_key(&own, None, &mut stored), None, "nothing typed: no key, and no prompt");
        assert_eq!(listing_key(&own, Some("  "), &mut stored), None);
        let review = model("https://api.openai.com/v1/chat/completions", ManualKey::Automatic);
        assert_eq!(listing_key(&review, None, &mut |_| Some(crate::ai_turn::REVIEW_KEY.to_string())), None, "the App Review key contacts nothing");
        assert!(!format!("{:?}", ListKey("sk-secret".into())).contains("sk-secret"));
    }

    /// Nothing lists models on a timer or at startup: the cache with nothing configured, and a
    /// model list that was never started, send nothing.
    #[test]
    fn fetch_models_asks_only_when_pressed() {
        let rec = Recorded::new(vec![Reply::status(200, TAGS)]);
        let mut c = Cache::default();
        for _ in 0..3 {
            assert!(!c.tick(Instant::now(), &rec, &[], noop()));
        }
        assert!(rec.requests().is_empty());
        let rec = Recorded::new(vec![Reply::ok(&[br#"{"data":[{"id":"m"}]}"#])]);
        let mut l = ModelList::start(&list("http://localhost:8000/v1", Api::ChatCompletions, None, &[]), &Proxy::System, &rec, noop());
        assert_eq!(rec.requests().len(), 1, "one request, when started");
        assert!(l.poll().is_some());
        assert_eq!(l.poll(), None, "and it answers once");
        assert_eq!(rec.requests().len(), 1);
    }

    #[test]
    fn cache_follows_iterm2() {
        let e = "http://h.test:11434/api/chat";
        let cfg = vec![(e.to_string(), Vec::new())];
        let none = Recorded::new(Vec::new());
        let mut c = Cache::default();
        let t0 = Instant::now();
        assert_eq!(c.next_due(t0), None, "nothing configured yet");
        // First sight: due at once.
        let rec = Recorded::new(vec![Reply::status(200, TAGS_FULL)]);
        assert!(!c.tick(t0, &rec, &cfg, noop()));
        assert!(c.tick(t0, &rec, &cfg, noop()), "the models arrived");
        assert_eq!(names_of(&c.models(e, &[])), ["llama3.3", "phi4"]);
        // Healthy: again 300 s later.
        assert_eq!(c.next_due(t0), Some(t0 + HEALTHY_TTL));
        c.tick(t0 + Duration::from_secs(299), &none, &cfg, noop());
        assert!(none.requests().is_empty());
        // A failure keeps the models and retries 5 s later.
        let mut now = t0 + HEALTHY_TTL;
        let fail = Recorded::new((0..8).map(|_| Reply::failed("Could not connect to the server.")).collect());
        c.tick(now, &fail, &cfg, noop());
        assert!(!c.tick(now, &fail, &cfg, noop()));
        assert_eq!(fail.requests().len(), 1);
        assert_eq!(c.models(e, &[]).len(), 2, "a failure keeps the last good models");
        assert_eq!(c.next_due(now), Some(now + RETRY_TTL));
        c.tick(now + Duration::from_secs(4), &none, &cfg, noop());
        assert!(none.requests().is_empty());
        // Six automatic retries after the first failure (iTerm2 retries while failures <= 6), then
        // nothing until a forced refresh.
        for attempt in 2..=7 {
            now += RETRY_TTL;
            c.tick(now, &fail, &cfg, noop());
            c.tick(now, &fail, &cfg, noop());
            assert_eq!(fail.requests().len(), attempt);
        }
        assert_eq!(c.next_due(now), None);
        c.tick(now + Duration::from_secs(3600), &none, &cfg, noop());
        assert!(none.requests().is_empty(), "no automatic retry after {MAX_RETRIES} retries");
        // A read still asks a stale server again (`OC:144-170`): once the retry interval has
        // passed since the last attempt, whatever the retry count.
        c.wanted(now + Duration::from_secs(4), &none, &cfg, noop());
        assert!(none.requests().is_empty(), "not before the retry interval");
        let late = now + RETRY_TTL;
        let rec = Recorded::new(vec![Reply::failed("Could not connect to the server."), Reply::status(200, TAGS_FULL)]);
        c.wanted(late, &rec, &cfg, noop());
        c.wanted(late, &rec, &cfg, noop());
        assert_eq!(rec.requests().len(), 1, "one request per read while one runs");
        c.tick(late, &rec, &cfg, noop());
        assert_eq!(c.next_due(late), None, "the automatic chain stays capped");
        c.wanted(late + RETRY_TTL, &rec, &cfg, noop());
        c.tick(late + RETRY_TTL, &rec, &cfg, noop());
        assert_eq!(rec.requests().len(), 2);
        assert_eq!(c.next_due(late + RETRY_TTL), Some(late + RETRY_TTL + HEALTHY_TTL), "healthy again");
        c.wanted(late + RETRY_TTL + Duration::from_secs(299), &none, &cfg, noop());
        assert!(none.requests().is_empty(), "a healthy server is read from the cache");
        let rec = Recorded::new(vec![Reply::status(200, TAGS_FULL)]);
        let t = c.refresh(e, &[], true, &rec, noop());
        assert_eq!(run(&mut c, &rec, t), Outcome { count: 2, failed: false, error: None });

        // A server that had models and answers an empty list keeps them until the third empty list
        // in a row; the refresh reports what the cache holds.
        let rec = Recorded::new(vec![Reply::status(200, EMPTY), Reply::status(200, EMPTY), Reply::status(200, EMPTY)]);
        for (i, kept) in [(1, 2), (2, 2), (3, 0)] {
            let t = c.refresh(e, &[], true, &rec, noop());
            let o = run(&mut c, &rec, t);
            assert_eq!((o.count, o.failed), (kept, false), "empty list {i}");
            assert_eq!(c.models(e, &[]).len(), kept, "empty list {i}");
        }

        // A forced refresh while one runs joins it: one request, both tickets finish.
        let rec = Recorded::new(vec![Reply::status(200, TAGS_FULL)]);
        let mut c = Cache::default();
        let a = c.refresh(e, &[], false, &rec, noop());
        let b = c.refresh(e, &[], true, &rec, noop());
        assert_ne!(a, b);
        assert_eq!(run(&mut c, &rec, a).count, 2);
        assert_eq!(c.finished(b).map(|o| o.count), Some(2));
        assert_eq!(rec.requests().len(), 1);
        assert_eq!(c.finished(b), None, "an outcome is taken once");

        // Bucket keys.
        assert_eq!(bucket_key("http://h/api/chat", &[]), "http://h/api/chat");
        assert_eq!(bucket_key("http://h/api/chat", &pairs(&[("B", "2"), ("A", "1")])), "http://h/api/chat|ee79863e72d635a6");
        assert_eq!(bucket_key("http://h/api/chat", &pairs(&[("A", "1"), ("B", "2")])), bucket_key("http://h/api/chat", &pairs(&[("B", "2"), ("A", "1")])));
        assert_eq!(bucket_key("http://h/api/chat", &pairs(&[("Authorization", "Bearer t")])), "http://h/api/chat|85fe928ef19ede36");
    }

    #[test]
    fn cache_persists_like_iterm2() {
        let _td = TempDir::new("ollama-models-te");
        let path = _td.file("x.json");
        let auth = pairs(&[("Authorization", "Bearer t")]);
        let cfg = vec![(OLLAMA_ENDPOINT.to_string(), Vec::new()), (GPU.to_string(), auth.clone())];
        let mut c = Cache::load(&path);
        let rec = Recorded::new(vec![Reply::status(200, TAGS_FULL), Reply::status(200, TAGS_FULL)]);
        let now = Instant::now();
        c.tick(now, &rec, &cfg, noop());
        assert!(c.tick(now, &rec, &cfg, noop()));
        c.save();
        let text = std::fs::read_to_string(&path).expect("saved");
        assert!(!text.contains("Bearer"), "the header value never reaches the file");
        let v: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        let buckets = &v[PERSIST_KEY];
        let gpu = &buckets[bucket_key(GPU, &auth).as_str()];
        assert_eq!(
            gpu,
            &serde_json::json!({"endpoint": GPU, "models": [
                {"name": "llama3.3", "ctx": 131072, "features": ["streaming", "functionCalling"]},
                {"name": "phi4", "ctx": 16384, "features": ["streaming", "configurableThinking", "vision"]},
            ]})
        );
        assert_eq!(buckets[OLLAMA_ENDPOINT]["endpoint"], OLLAMA_ENDPOINT);

        // Loading restores the models at once (a stale snapshot is due for a refresh) and drops
        // buckets no longer configured.
        let mut c2 = Cache::load(&path);
        assert_eq!(c2.models(GPU, &auth), c.models(GPU, &auth));
        assert_eq!(c2.next_due(now), None, "no configs seen yet");
        let rec = Recorded::new(vec![Reply::failed("Could not connect to the server.")]);
        c2.tick(now, &rec, &cfg[..1], noop());
        assert_eq!(rec.requests().len(), 1, "a restored bucket is refreshed");
        assert!(c2.models(GPU, &auth).is_empty(), "an unconfigured bucket was pruned");
        c2.tick(now, &rec, &cfg[..1], noop());
        assert_eq!(c2.models(OLLAMA_ENDPOINT, &[]).len(), 2, "a failure keeps the restored models");
        c2.save();
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v[PERSIST_KEY].as_object().map(|o| o.len()), Some(1));
        // discovered() answers the configured buckets.
        let d = c.discovered(&cfg[..1]);
        assert_eq!(d.servers.len(), 1);
        assert_eq!((d.servers[0].endpoint.as_str(), d.servers[0].models.len()), (OLLAMA_ENDPOINT, 2));
        assert_eq!(c.discovered(&cfg).servers.len(), 2);
    }

    #[test]
    fn configs_follow_iterm2() {
        let _td = TempDir::new("ai-discovery-tes");
        let mut g = Globals::empty(&_td.file("x.toml"));
        assert_eq!(configs(&g), [(OLLAMA_ENDPOINT.to_string(), Vec::new())]);
        let t: Table = r#"v = [{name="a", url="http://a/v1"}, {name="d", url="http://gpu:11434/api/chat", dynamicModels=true, customHeaders=[{name="X-A", value="1"}]}, {name="e", url="", dynamicModels=true}]"#.parse().unwrap();
        g.set(crate::ai_settings::MANUAL_MODELS, t["v"].clone());
        assert_eq!(configs(&g), [(OLLAMA_ENDPOINT.to_string(), Vec::new()), ("http://gpu:11434/api/chat".to_string(), pairs(&[("X-A", "1")]))]);
    }

    #[test]
    fn settings_probe_follows_iterm2() {
        let ok = Outcome { count: 1, failed: false, error: None };
        let failed = Outcome { count: 0, failed: true, error: Some("x".into()) };
        assert_eq!(probe_outcome(&ok, false), Probe::Keep);
        assert_eq!(probe_outcome(&ok, true), Probe::Restore);
        assert_eq!(probe_outcome(&failed, true), Probe::Restore);
        assert_eq!(
            probe_outcome(&failed, false),
            Probe::RestoreAndTell("Could not reach the Ollama server at http://localhost:11434/api/chat. Make sure Ollama is running, then try again.".into())
        );
        assert_eq!(refreshed_body(3), "Found 3 installed models. Choose one from the Model popup, or \u{201c}All installed models\u{201d} to expose every one.");
        for (text, expected) in [
            (PROBE_TITLE, "Contacting Ollama\u{2026}"),
            (PROBE_BODY, "Fetching the models installed on your local Ollama server."),
            (UNREACHABLE_TITLE, "Could Not Reach Ollama"),
            (NO_MODELS_FOUND, "No models found (is Ollama running?)"),
            (SAME_AS_REGULAR, "Same as regular model"),
            (FETCH_MODELS, "Fetch Models"),
            (REFRESH_MODELS, "Refresh Models"),
            (FETCHING, "Fetching\u{2026}"),
            (NO_MODELS_DISCOVERED, "No models discovered (click Refresh Models)"),
            (REACH_SERVER_TITLE, "Could Not Reach Server"),
            (REACH_SERVER_BODY, "Could not reach the Ollama server to list its models. Check that it is running and the URL is correct."),
            (REFRESHED_TITLE, "Models Refreshed"),
            (FETCH_FAILED_TITLE, "Could Not Fetch Models"),
            (ALL_INSTALLED, "All installed models"),
            (MISSING_URL_TITLE, "Missing URL"),
            (MISSING_URL_BODY, "Enter the server URL before fetching models."),
            (NO_MODELS, "No installed models were found on the Ollama server."),
        ] {
            assert_eq!(text, expected);
        }
        // The server may or may not be Ollama, so the text names the server (QA F-093).
        assert_eq!(unreachable("h", "e"), "Could not reach the server at h to list its models: e");
    }
}
