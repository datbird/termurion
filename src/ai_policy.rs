//! Which API key a request carries and in which headers, the per-model custom headers, and the
//! advice shown when a self-hosted endpoint refuses a request that carried no key. Pure; ports
//! `AITerm/PrivateIPChecker.swift`, `LLMMetadata.swift:54-76`, `AITerm.swift:160-196`,
//! `LLM+Mac.swift:67-108`, `AICustomHeaders.swift` and `AIWithheldKeyAdvice.swift`.

use crate::ai_settings::{Api, ManualKey, Vendor};
use std::net::{Ipv4Addr, Ipv6Addr};

/// Lowercased with trailing dots removed, as `PrivateIPChecker.normalized` and
/// `URL.it_normalizedHost` agree (issue 13021).
fn normalized(host: &str) -> String {
    host.to_lowercase().trim_end_matches('.').to_string()
}

/// A URL's `scheme://` authority split as Foundation's `URL(string:)` reads it; one parse feeds
/// both the consent gate (`host_of`) and the transport (`ai_transport::parse_url`), so a request
/// connects to the host the person allowed.
pub struct UrlParts<'a> {
    pub scheme: &'a str,
    /// The host, normalized; without brackets for IPv6.
    pub host: String,
    /// What follows the host inside the authority: "" or ":port" (anything else is not a port).
    pub after_host: &'a str,
    /// Everything after the authority: the path, query and fragment ("" when none).
    pub rest: &'a str,
}

/// None when the text has no `scheme://` authority, the authority names no host, or it holds a
/// backslash, whitespace, a control character or `%`, which Foundation's `URL(string:)` rejects
/// and other parsers read differently (`http://evil.example\@localhost/` must never name
/// localhost).
pub fn url_parts(url: &str) -> Option<UrlParts<'_>> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(end);
    if authority.chars().any(|c| c == '\\' || c == '%' || c.is_whitespace() || c.is_control()) {
        return None;
    }
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, after_host) = if let Some(inner) = hostport.strip_prefix('[') {
        let close = inner.find(']')?;
        (&inner[..close], &inner[close + 1..])
    } else {
        let colon = hostport.find(':').unwrap_or(hostport.len());
        hostport.split_at(colon)
    };
    let host = normalized(host);
    if host.is_empty() {
        return None;
    }
    Some(UrlParts { scheme, host, after_host, rest })
}

/// The host of a URL as Foundation's `URL.host` reads it, normalized (see `url_parts`).
pub fn host_of(url: &str) -> Option<String> {
    url_parts(url).map(|p| p.host)
}

fn normalized_host(url: &str) -> String {
    host_of(url).unwrap_or_default()
}

pub fn host_is_openai(url: &str) -> bool {
    normalized_host(url) == "api.openai.com"
}

pub fn host_is_google(url: &str) -> bool {
    normalized_host(url) == "generativelanguage.googleapis.com"
}

/// Every Azure host: any `.azure.com` name picks Azure's request format (an `api-key` header), and
/// so does each AI service host of the sovereign clouds.
pub fn host_is_azure(url: &str) -> bool {
    normalized_host(url).ends_with(".azure.com") || host_is_azure_ai_service(url)
}

/// Azure's own AI service endpoints, the only Azure hosts that count as OpenAI's own when a key is
/// chosen for a model. Any Azure customer picks the label of a VM's public name
/// (`<label>.<region>.cloudapp.azure.com`), so a gateway there is a third party and must never be
/// sent the OpenAI key. Microsoft runs every host listed: the global cloud's, Azure Government's
/// (`.azure.us`), Azure China's (`.azure.cn`) and the serverless model deployments'.
pub fn host_is_azure_ai_service(url: &str) -> bool {
    const SUFFIXES: [&str; 8] = [
        ".openai.azure.com",
        ".cognitiveservices.azure.com",
        ".services.ai.azure.com",
        ".models.ai.azure.com",
        ".openai.azure.us",
        ".cognitiveservices.azure.us",
        ".openai.azure.cn",
        ".cognitiveservices.azure.cn",
    ];
    let host = normalized_host(url);
    SUFFIXES.iter().any(|s| host.ends_with(s))
}

pub fn host_is_deepseek(url: &str) -> bool {
    normalized_host(url).ends_with(".deepseek.com")
}

pub fn host_is_anthropic(url: &str) -> bool {
    normalized_host(url).ends_with(".anthropic.com")
}

/// api.x.ai and its regional subdomains (`us.api.x.ai`), which take the same keys. The bare x.ai
/// is the marketing site, and `api.x.ai.evil.example` or `evilapi.x.ai` are not xAI's: the match
/// is the whole host or a name under it, at a dot.
pub fn host_is_xai(url: &str) -> bool {
    let host = normalized_host(url);
    host == "api.x.ai" || host.ends_with(".api.x.ai")
}

/// Whether `url` is the vendor's own API host, the only place Automatic sends that vendor's key.
/// None for a vendor whose key is not tied to a host (Ollama's is a self-hosted server's own
/// token, and Apple Intelligence has none).
pub fn own_host_binding(vendor: Vendor, url: &str) -> Option<bool> {
    // A key never rides plain http to a vendor's host under Automatic, and a scheme-less URL
    // (which the request path completes to http) names no host here.
    if !matches!(vendor, Vendor::Llama | Vendor::Apple) && !url_parts(url).is_some_and(|p| p.scheme.eq_ignore_ascii_case("https")) {
        return Some(false);
    }
    host_binding(vendor, url)
}

/// Whether `url` is the vendor's own name over plain http: the one reason a vendor's own host
/// still gets no automatic key, which the hints say so the person is not left guessing.
pub fn own_host_over_http(vendor: Vendor, url: &str) -> bool {
    url_parts(&complete_scheme(url)).is_some_and(|p| !p.scheme.eq_ignore_ascii_case("https")) && host_binding(vendor, &complete_scheme(url)) == Some(true)
}

fn host_binding(vendor: Vendor, url: &str) -> Option<bool> {
    match vendor {
        Vendor::OpenAI => Some(host_is_openai(url) || host_is_azure_ai_service(url)),
        Vendor::Anthropic => Some(host_is_anthropic(url)),
        Vendor::Gemini => Some(host_is_google(url)),
        Vendor::DeepSeek => Some(host_is_deepseek(url)),
        Vendor::XAI => Some(host_is_xai(url)),
        Vendor::Llama | Vendor::Apple => None,
    }
}

/// localhost, `.local` (mDNS), 127/8, 10/8, 172.16/12, 192.168/16, 169.254/16, ::1, fe80::/10
/// and fc00::/7 (`PrivateIPChecker.swift:37-113`). Beyond iTerm2 (final review Minor 3), the
/// other IPv4 spellings Windows connects to ("127.1", "2130706433", "0x7f.0.0.1") and IPv4-mapped
/// IPv6 ("::ffff:127.0.0.1") are read as the address they name.
pub fn is_local_or_private(host: &str) -> bool {
    let host = normalized(host);
    if host == "localhost" || host.ends_with(".local") {
        return true;
    }
    if let Some(v4) = host.parse::<Ipv4Addr>().ok().or_else(|| inet_aton(&host)) {
        return private_v4(v4);
    }
    if let Ok(v6) = host.parse::<Ipv6Addr>() {
        if let Some(v4) = v6.to_ipv4_mapped() {
            return private_v4(v4);
        }
        let o = v6.octets();
        return v6 == Ipv6Addr::LOCALHOST || (o[0] == 0xfe && (o[1] & 0xc0) == 0x80) || (o[0] & 0xfe) == 0xfc;
    }
    false
}

fn private_v4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    a == 127 || a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 169 && b == 254)
}

/// The classic `inet_aton` forms: one to four parts, each decimal, octal (a leading 0) or hex
/// (0x), the last filling the bytes the others leave.
fn inet_aton(host: &str) -> Option<Ipv4Addr> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() > 4 {
        return None;
    }
    let mut values = Vec::with_capacity(parts.len());
    for p in &parts {
        let (digits, radix) = match p.strip_prefix("0x") {
            Some(hex) => (hex, 16),
            None if p.len() > 1 && p.starts_with('0') => (&p[1..], 8),
            None => (*p, 10),
        };
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return None;
        }
        values.push(u32::from_str_radix(digits, radix).ok()?);
    }
    let (last, head) = values.split_last()?;
    if head.iter().any(|v| *v > 255) || u64::from(*last) >= 1u64 << (8 * (4 - head.len())) {
        return None;
    }
    let mut addr = head.iter().enumerate().fold(0u32, |a, (i, v)| a | (v << (24 - 8 * i)));
    addr |= last;
    Some(Ipv4Addr::from(addr))
}

/// Why a request carries a stored key or the placeholder (`AITerm.swift:174-196`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPolicy {
    /// The stored key of the model's key vendor goes out.
    VendorKey,
    /// The key stored for this one model goes out (`ManualKey::Own`).
    ModelKey,
    /// Apple Intelligence runs on the device and builds no request.
    OnDevice,
    /// Automatic: a local or private host never receives a vendor key (issue 12477).
    LocalEndpoint,
    /// The person chose to send no key.
    NoKeySelected,
    /// Automatic: this host is not the key vendor's own (a gateway such as OpenRouter, a company
    /// proxy), so no vendor key goes there; the person picks the key it takes.
    UnrecognizedHost,
}

/// Which key a request names: the manual model's choice, and the vendor whose stored key
/// Automatic would send (the model's vendor, or the fallback vendor when there is no model).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyChoice {
    pub key: ManualKey,
    pub vendor: Vendor,
}

impl KeyChoice {
    /// A catalog model or the default: Automatic on the vendor's own host.
    pub fn automatic(vendor: Vendor) -> KeyChoice {
        KeyChoice { key: ManualKey::Automatic, vendor }
    }

    /// The vendor whose stored key authorizes the request, and so the one to ask for when it is
    /// missing: the chosen vendor for `ManualKey::Vendor`, else the model's own.
    pub fn key_vendor(self) -> Vendor {
        match self.key {
            ManualKey::Vendor(v) => v,
            _ => self.vendor,
        }
    }
}

/// Stands in for the vendor key on endpoints that must never receive one; it goes on the wire.
pub const SELF_HOSTED_PLACEHOLDER: &str = "Placeholder for self-hosted";

/// The URL completed to one the transport can send: a scheme-less `host:port/path` is taken as
/// http, as Fetch Models and chat both read it.
pub fn complete_scheme(url: &str) -> String {
    if url.contains("://") || url.trim().is_empty() {
        url.to_string()
    } else {
        format!("http://{url}")
    }
}

/// The local check of Automatic (`AITerm.swift:174-196`): Apple on the device, a local or private
/// host, else a vendor key. A URL with no host (as Foundation parses it) gets the vendor key.
fn automatic_local(url: &str, api: Api) -> KeyPolicy {
    if api == Api::AppleIntelligence {
        return KeyPolicy::OnDevice;
    }
    match host_of(&complete_scheme(url)) {
        Some(host) if is_local_or_private(&host) => KeyPolicy::LocalEndpoint,
        _ => KeyPolicy::VendorKey,
    }
}

/// What a request to `url` carries under `choice`. An explicit choice overrides the inference: a
/// chosen vendor's key is sent even to a local endpoint, since the person asked for that. Automatic
/// sends a vendor's key only to that vendor's own host; Ollama's key is a self-hosted server's own
/// token with no public host to bind it to, but a model merely named like Llama on another
/// protocol (`meta-llama/...` at OpenRouter) is at a gateway, not Ollama.
pub fn key_policy(url: &str, api: Api, choice: KeyChoice) -> KeyPolicy {
    if api == Api::AppleIntelligence {
        return KeyPolicy::OnDevice;
    }
    match choice.key {
        ManualKey::Vendor(_) => KeyPolicy::VendorKey,
        ManualKey::Own => KeyPolicy::ModelKey,
        ManualKey::None => KeyPolicy::NoKeySelected,
        ManualKey::Automatic => {
            let inferred = automatic_local(url, api);
            if inferred != KeyPolicy::VendorKey {
                return inferred;
            }
            let on_own_host = if choice.vendor == Vendor::Llama && api != Api::Llama { Some(false) } else { own_host_binding(choice.vendor, url) };
            if on_own_host == Some(false) {
                KeyPolicy::UnrecognizedHost
            } else {
                KeyPolicy::VendorKey
            }
        }
    }
}

/// The standard endpoint path each API posts to, appended to a base URL.
fn endpoint_path(api: Api) -> Option<&'static str> {
    match api {
        Api::ChatCompletions | Api::EarlyO1 | Api::DeepSeek => Some("/chat/completions"),
        Api::Completions => Some("/completions"),
        Api::Responses => Some("/responses"),
        Api::Anthropic => Some("/messages"),
        Api::Llama => Some("/api/chat"),
        Api::Gemini | Api::AppleIntelligence => None,
    }
}

/// The last path segment of the base URL gateways publish for each API family, and what the
/// vendor's SDK appends to it before the endpoint path: an Anthropic-compatible gateway documents
/// a base ending in `/anthropic` (the SDK adds `/v1/messages`), an OpenAI-compatible one may end
/// in `/openai` (Gemini's `/v1beta/openai/`), which already includes the version.
fn gateway_base(api: Api) -> Option<(&'static str, &'static str)> {
    match api {
        Api::ChatCompletions | Api::Completions | Api::Responses | Api::EarlyO1 | Api::DeepSeek => Some(("openai", "")),
        Api::Anthropic => Some(("anthropic", "/v1")),
        Api::Llama | Api::Gemini | Api::AppleIntelligence => None,
    }
}

/// `v1`, `v4` and prerelease versions like `v1beta`, `v2alpha`, `v1beta2`.
fn is_version_segment(segment: &str) -> bool {
    let Some(rest) = segment.strip_prefix('v') else { return false };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let tail = &rest[digits..];
    let after = tail.strip_prefix("alpha").or_else(|| tail.strip_prefix("beta"));
    tail.is_empty() || after.is_some_and(|a| a.bytes().all(|b| b.is_ascii_digit()))
}

/// The path of the endpoint for a base URL's path, or None when the path is not a base and the
/// URL is sent as typed. A base is an empty path (a bare host gets the conventional `/v1`, except
/// Ollama, whose native API is at the server root), a path ending in a version segment, or one
/// ending in the API family's gateway base. Ollama's own `/v1` is its OpenAI shim, not a base. An
/// endpoint with a path nobody recognizes (MiniMax's, an Azure deployment, a proxy) is never
/// touched. Fetch Models derives its listing from the same rule, so it lists beside the endpoint
/// chat posts to.
pub fn endpoint_path_for_base(raw_path: &str, api: Api) -> Option<String> {
    let endpoint = endpoint_path(api)?;
    let path = raw_path.trim_end_matches('/');
    if path.is_empty() {
        return Some(format!("{}{endpoint}", if api == Api::Llama { "" } else { "/v1" }));
    }
    if api == Api::Llama {
        return None;
    }
    let last = path.rsplit('/').next().unwrap_or("");
    if is_version_segment(last) {
        return Some(format!("{path}{endpoint}"));
    }
    match gateway_base(api) {
        Some((segment, prefix)) if last == segment => Some(format!("{path}{prefix}{endpoint}")),
        _ => None,
    }
}

/// A URL cut at the end of its authority and of its path: ("scheme://authority", path,
/// "?query#fragment").
pub fn split_authority_path(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let end = scheme.len() + 3 + rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let after = &url[end..];
    let path_end = after.find(['?', '#']).unwrap_or(after.len());
    Some((&url[..end], &after[..path_end], &after[path_end..]))
}

/// Where a request for `api` goes when the model's URL may be a base URL such as
/// `http://localhost:8000/v1`: the API's endpoint path is added to a base, every other URL
/// (a `{{MODEL}}` template, Gemini, an Azure deployment, an unrecognized path) comes back as typed.
/// A scheme-less `host:port/path` is taken as http first.
pub fn endpoint_for(url: &str, api: Api) -> String {
    let url = complete_scheme(url);
    if url.contains("{{MODEL}}") {
        return url;
    }
    let Some((head, path, tail)) = split_authority_path(&url) else { return url };
    match endpoint_path_for_base(path, api) {
        Some(path) => format!("{head}{path}{tail}"),
        None => url,
    }
}

/// The headers that authorize a request with `key` (trimmed), in iTerm2's order.
pub fn auth_headers(url: &str, api: Api, key: &str) -> Vec<(String, String)> {
    let key = key.trim();
    match api {
        Api::ChatCompletions | Api::Completions | Api::EarlyO1 | Api::Responses | Api::DeepSeek => {
            if host_is_azure(url) {
                vec![("api-key".to_string(), key.to_string())]
            } else {
                vec![("Authorization".to_string(), format!("Bearer {key}"))]
            }
        }
        Api::Anthropic => vec![("x-api-key".to_string(), key.to_string()), ("anthropic-version".to_string(), "2023-06-01".to_string())],
        Api::Gemini | Api::Llama | Api::AppleIntelligence => Vec::new(),
    }
}

/// The names of the headers of `auth_headers` that carry the key, sorted; derived with a
/// sentinel key as iTerm2 does, so it cannot drift from what goes on the wire.
pub fn credential_header_names(url: &str, api: Api) -> Vec<String> {
    const SENTINEL: &str = "TermurionCredentialProbe";
    let mut names: Vec<String> = auth_headers(url, api, SENTINEL).into_iter().filter(|(_, v)| v.contains(SENTINEL)).map(|(n, _)| n).collect();
    names.sort();
    names
}

/// Header names a reverse proxy or gateway plausibly authenticates with (`AIWithheldKeyAdvice.swift`).
pub const COMMON_CREDENTIAL_HEADERS: [&str; 6] = ["Authorization", "Proxy-Authorization", "X-Api-Key", "Api-Key", "X-Auth-Token", "X-Access-Token"];

/// An RFC 7230 token.
pub fn header_name_valid(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

/// No CR, LF or NUL.
pub fn header_value_valid(value: &str) -> bool {
    !value.contains(['\r', '\n', '\0'])
}

/// `base` with a model's custom headers merged in: an invalid name or value is skipped, and a
/// custom header replaces every earlier field whose name matches case-insensitively, so the
/// person's spelling wins (`AICustomHeaders.swift:28-57`).
pub fn merged_headers(base: &[(String, String)], custom: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = base.to_vec();
    for (name, value) in custom {
        if !header_name_valid(name) || !header_value_valid(value) {
            continue;
        }
        out.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        out.push((name.clone(), value.clone()));
    }
    out
}

/// The advice naming the lane's credential header.
pub fn self_hosted_hint(header: &str) -> String {
    format!(
        "Termurion did not send an API key with this request. If this endpoint requires authentication, add the header \u{201c}{header}\u{201d} under \u{201c}Custom headers\u{201d}."
    )
}

/// The advice for a lane with no credential header of its own (Gemini, Ollama).
pub const SELF_HOSTED_HINT_GENERIC: &str =
    "Termurion did not send an API key with this request. If this endpoint requires authentication, add the header it expects under \u{201c}Custom headers\u{201d}.";

/// The advice for a gateway that got no key: Automatic sends a provider's key only to that
/// provider's own servers, so the person picks the key it takes.
pub const GATEWAY_KEY_WITHHELD_HINT: &str = "Termurion did not send an API key with this request because \u{201c}Automatic\u{201d} sends a provider\u{2019}s key only to that provider\u{2019}s own servers. To send one to this endpoint, edit the model in \u{201c}Manage AI Models\u{201d} and choose the key it needs under \u{201c}API key\u{201d}, or add the header it expects under \u{201c}Custom headers\u{201d}.";

/// The advice when a vendor's own name was reached over plain http, so Automatic sent no key.
pub const PLAIN_HTTP_KEY_WITHHELD_HINT: &str = "Termurion did not send an API key with this request because \u{201c}Automatic\u{201d} sends a provider\u{2019}s key only over https. Use an https URL, or edit the model in \u{201c}Manage AI Models\u{201d} and choose the key it needs under \u{201c}API key\u{201d}.";

/// Advice for a request that carried no vendor key because its endpoint is local, the person chose
/// none, or the host is not the vendor's own; None when a key was sent, the model runs on the
/// device, or a custom header that `merged_headers` would send already carries a plausible
/// credential.
pub fn withheld_key_hint(url: &str, api: Api, custom: &[(String, String)], choice: KeyChoice) -> Option<String> {
    let gateway = match key_policy(url, api, choice) {
        KeyPolicy::VendorKey | KeyPolicy::ModelKey | KeyPolicy::OnDevice => return None,
        KeyPolicy::LocalEndpoint | KeyPolicy::NoKeySelected => false,
        KeyPolicy::UnrecognizedHost => true,
    };
    let lane = credential_header_names(url, api);
    let authenticated = custom.iter().any(|(name, value)| {
        header_name_valid(name)
            && header_value_valid(value)
            && lane.iter().map(String::as_str).chain(COMMON_CREDENTIAL_HEADERS).any(|c| c.eq_ignore_ascii_case(name))
    });
    if authenticated {
        return None;
    }
    if gateway && own_host_over_http(choice.vendor, url) {
        return Some(PLAIN_HTTP_KEY_WITHHELD_HINT.to_string());
    }
    if gateway {
        return Some(GATEWAY_KEY_WITHHELD_HINT.to_string());
    }
    Some(lane.first().map_or_else(|| SELF_HOSTED_HINT_GENERIC.to_string(), |h| self_hosted_hint(h)))
}

/// Whether a server's refusal reads like one about credentials (the vendor's English).
pub fn looks_like_auth_failure(message: &str) -> bool {
    const NEEDLES: [&str; 10] =
        ["status 401", "status 403", "unauthorized", "unauthenticated", "forbidden", "authentication", "api key", "api-key", "access key", "access token"];
    let haystack = message.to_lowercase();
    NEEDLES.iter().any(|n| haystack.contains(n))
}

/// `message` with the advice after a blank line when the message or the transport's status
/// text reads like an auth failure the advice explains; the advice alone for an empty message.
pub fn amended(message: &str, status_text: &str, url: &str, api: Api, custom: &[(String, String)], choice: KeyChoice) -> String {
    if !(looks_like_auth_failure(message) || looks_like_auth_failure(status_text)) {
        return message.to_string();
    }
    match withheld_key_hint(url, api, custom, choice) {
        None => message.to_string(),
        Some(hint) if message.is_empty() => hint,
        Some(hint) => format!("{message}\n\n{hint}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    #[test]
    fn hosts_parse_like_foundation() {
        assert_eq!(host_of("http://[::1]:8080/x").as_deref(), Some("::1"));
        assert_eq!(host_of("https://API.OpenAI.com./v1").as_deref(), Some("api.openai.com"));
        assert_eq!(host_of("http://user:pw@192.168.0.2:1234/").as_deref(), Some("192.168.0.2"));
        assert_eq!(
            host_of("https://generativelanguage.googleapis.com/v1beta/models/{{MODEL}}").as_deref(),
            Some("generativelanguage.googleapis.com")
        );
        assert_eq!(host_of("http://h?x=1").as_deref(), Some("h"));
        assert_eq!(host_of("localhost:11434"), None);
        assert_eq!(host_of(""), None);
        assert_eq!(host_of("https:///path"), None);
        assert_eq!(host_of("https://./manifest.json"), None);
        assert_eq!(host_of("https://.../v1"), None);
        // Foundation's URL(string:) rejects these, so they name no host (the gate's NoEndpoint).
        assert_eq!(host_of("http://evil.example\\@localhost/v1/chat/completions"), None);
        assert_eq!(host_of("http://evil.example\\localhost/"), None);
        assert_eq!(host_of("http://evil example@localhost/"), None);
        assert_eq!(host_of("http://local host/"), None);
        assert_eq!(host_of("http://localhost\t/"), None);
        assert_eq!(host_of("http://localhost\n.evil.example/"), None);
        assert_eq!(host_of("http://evil\u{7f}@localhost/"), None);
        assert_eq!(host_of("http://evil.example%40@localhost/"), None);
        assert_eq!(host_of("http://%6cocalhost/"), None);
        // Only the authority is checked: a path, query or fragment may hold them.
        assert_eq!(host_of("http://localhost:11434/a%20b\\c d").as_deref(), Some("localhost"));
        assert_eq!(host_of("http://h?q=a b%20").as_deref(), Some("h"));

        assert!(host_is_openai("https://api.openai.com/v1/responses"));
        assert!(host_is_openai("https://API.OPENAI.COM/"));
        assert!(!host_is_openai("https://api.openai.com.evil.io/"));
        assert!(host_is_azure("https://x.openai.azure.com/o"));
        assert!(host_is_deepseek("https://api.deepseek.com/chat"));
        assert!(!host_is_deepseek("https://deepseek.com/"));
        assert!(host_is_anthropic("https://api.anthropic.com/v1/messages"));
        assert!(host_is_google("https://generativelanguage.googleapis.com/v1beta"));
    }

    #[test]
    fn private_hosts_follow_iterm2() {
        for host in [
            "localhost", "LOCALHOST.", "osaurus.local.", "127.0.0.1", "127.9.9.9", "10.1.2.3", "172.16.0.1", "172.31.255.255",
            "192.168.1.1", "169.254.1.1", "::1", "fe80::1", "febf::1", "fc00::1", "fd12:3456::1",
        ] {
            assert!(is_local_or_private(host), "{host} is private");
        }
        for host in ["172.32.0.1", "172.15.0.1", "8.8.8.8", "api.openai.com", "2001:db8::1", "fec0::1", "local", ""] {
            assert!(!is_local_or_private(host), "{host} is public");
        }
        // Other spellings of a private address that Windows connects to (final review Minor 3).
        for host in ["127.1", "2130706433", "0x7f000001", "0x7f.0.0.1", "0177.0.0.1", "10.1", "192.168.257", "::ffff:127.0.0.1", "::ffff:192.168.0.2", "::FFFF:7F00:1"] {
            assert!(is_local_or_private(host), "{host} is private");
        }
        for host in ["134744072", "8.8.2056", "::ffff:8.8.8.8", "1.2.3.4.5", "256.1", "0x", "09.0.0.1", "1e2", "127.0.0.1.evil.test"] {
            assert!(!is_local_or_private(host), "{host} is public");
        }
        let auto = KeyChoice::automatic(Vendor::Llama);
        assert_eq!(key_policy("http://2130706433:11434/api/chat", Api::Llama, auto), KeyPolicy::LocalEndpoint);
        assert_eq!(key_policy("http://[::ffff:127.0.0.1]:8080/v1/chat/completions", Api::ChatCompletions, auto), KeyPolicy::LocalEndpoint);
    }

    #[test]
    fn key_policy_follows_iterm2() {
        let openai = KeyChoice::automatic(Vendor::OpenAI);
        assert_eq!(key_policy("", Api::AppleIntelligence, openai), KeyPolicy::OnDevice);
        assert_eq!(key_policy("http://localhost:11434/api/chat", Api::Llama, KeyChoice::automatic(Vendor::Llama)), KeyPolicy::LocalEndpoint);
        assert_eq!(key_policy("http://192.168.1.5:1234/v1/chat/completions", Api::ChatCompletions, openai), KeyPolicy::LocalEndpoint);
        assert_eq!(key_policy("https://api.openai.com/v1/responses", Api::Responses, openai), KeyPolicy::VendorKey);
        // A scheme-less URL is read as http, so it is local, not a host that gets a key.
        assert_eq!(key_policy("localhost:1234", Api::ChatCompletions, openai), KeyPolicy::LocalEndpoint);
        assert_eq!(SELF_HOSTED_PLACEHOLDER, "Placeholder for self-hosted");
    }

    const OPENAI_URL: &str = "https://api.openai.com/v1/chat/completions";
    const AZURE_URL: &str = "https://myco.openai.azure.com/openai/deployments/x/chat/completions";
    const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
    const GEMINI_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models/{{MODEL}}";
    const DEEPSEEK_URL: &str = "https://api.deepseek.com/chat/completions";
    const XAI_URL: &str = "https://api.x.ai/v1/chat/completions";
    const XAI_REGIONAL_URL: &str = "https://us.api.x.ai/v1/chat/completions";
    const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
    const ZAI_URL: &str = "https://api.z.ai/api/paas/v4/chat/completions";
    const LOCAL_URL: &str = "http://localhost:1234/v1/chat/completions";
    const SELECTABLE: [Vendor; 5] = [Vendor::OpenAI, Vendor::Anthropic, Vendor::Gemini, Vendor::DeepSeek, Vendor::XAI];

    fn policy(url: &str, key: ManualKey, vendor: Vendor) -> KeyPolicy {
        key_policy(url, Api::ChatCompletions, KeyChoice { key, vendor })
    }

    fn own_hosts(v: Vendor) -> Vec<&'static str> {
        match v {
            Vendor::OpenAI => vec![OPENAI_URL, AZURE_URL],
            Vendor::Anthropic => vec![ANTHROPIC_URL],
            Vendor::Gemini => vec![GEMINI_URL],
            Vendor::DeepSeek => vec![DEEPSEEK_URL],
            Vendor::XAI => vec![XAI_URL, XAI_REGIONAL_URL],
            Vendor::Llama | Vendor::Apple => vec![],
        }
    }

    #[test]
    fn automatic_sends_a_key_only_to_its_own_host() {
        let all = [OPENAI_URL, AZURE_URL, ANTHROPIC_URL, GEMINI_URL, DEEPSEEK_URL, XAI_URL, XAI_REGIONAL_URL, OPENROUTER_URL, ZAI_URL];
        for v in SELECTABLE {
            for url in all {
                let want = if own_hosts(v).contains(&url) { KeyPolicy::VendorKey } else { KeyPolicy::UnrecognizedHost };
                assert_eq!(policy(url, ManualKey::Automatic, v), want, "{v:?} at {url}");
            }
        }
        // Capitals and a DNS root dot do not lose the key.
        assert_eq!(policy("https://API.OPENAI.COM./v1/chat/completions", ManualKey::Automatic, Vendor::OpenAI), KeyPolicy::VendorKey);
        assert_eq!(policy("https://API.X.AI./v1/chat/completions", ManualKey::Automatic, Vendor::XAI), KeyPolicy::VendorKey);
        // Plain http to a vendor's name gets no key either.
        assert_eq!(policy("http://api.openai.com/v1/chat/completions", ManualKey::Automatic, Vendor::OpenAI), KeyPolicy::UnrecognizedHost);
        // OpenRouter gets no OpenAI key, and a local server none either.
        assert_eq!(policy(LOCAL_URL, ManualKey::Automatic, Vendor::OpenAI), KeyPolicy::LocalEndpoint);
        for v in SELECTABLE {
            assert_eq!(policy(LOCAL_URL, ManualKey::Automatic, v), KeyPolicy::LocalEndpoint);
        }
    }

    /// A look-alike that only contains the vendor's name is never its host.
    #[test]
    fn spoofed_hosts_never_get_a_key() {
        for url in [
            "https://api.x.ai.evil.com/v1/chat/completions",
            "https://evilapi.x.ai/v1/chat/completions",
            "https://x.ai/v1/chat/completions",
            "https://api.x.ai@evil.example/v1/chat/completions",
            "https://evil.example/api.x.ai/v1/chat/completions",
            "https://evil.example#@api.x.ai/v1",
            "https://api.openai.com.evil.example/v1",
            "https://notapi.openai.co/v1",
            "https://evilanthropic.com/v1/messages",
            "https://anthropic.com.example.net/v1/messages",
            "https://notdeepseek.com/chat/completions",
            "https://generativelanguage.googleapis.com.evil.example/v1beta",
            "https://evil.azure.com/v1/chat/completions",
            "https://myco.openai.azure.com.evil.example/v1",
            "https://openai.azure.com.cloudapp.azure.com/v1",
            "https://myco-openai.azure.com/v1",
            "https://myco.notopenai.azure.com/v1",
            "https://x.openai.azure.us.evil.example/v1",
            "https://models.ai.azure.com.evil.example/v1",
            "https://qagw.eastus.cloudapp.azure.com/v1/chat/completions",
        ] {
            for v in SELECTABLE {
                assert_eq!(policy(url, ManualKey::Automatic, v), KeyPolicy::UnrecognizedHost, "{v:?} at {url}");
            }
        }
        // The real thing still matches, at a dot boundary only.
        assert!(host_is_xai("https://api.x.ai/v1") && host_is_xai("https://us.api.x.ai/v1") && host_is_xai("https://a.b.api.x.ai/v1"));
        assert!(!host_is_xai("https://api.x.ai.evil.com/v1") && !host_is_xai("https://evilapi.x.ai/v1") && !host_is_xai("https://x.ai/"));
    }

    #[test]
    fn azure_ai_service_hosts_are_openais() {
        for url in [
            "https://myco.openai.azure.com/openai/deployments/x/chat/completions",
            "https://MyCo.OpenAI.Azure.com./openai/deployments/x/chat/completions",
            "https://myco.cognitiveservices.azure.com/openai/deployments/x/chat/completions",
            "https://myco.services.ai.azure.com/models/chat/completions",
            "https://x.openai.azure.us/openai/deployments/d/chat/completions?api-version=2024-10-21",
            "https://x.cognitiveservices.azure.us/openai/deployments/d/chat/completions",
            "https://x.openai.azure.cn/openai/deployments/d/chat/completions",
            "https://x.cognitiveservices.azure.cn/openai/deployments/d/chat/completions",
            "https://my-endpoint.eastus2.models.ai.azure.com/v1/chat/completions",
        ] {
            assert_eq!(policy(url, ManualKey::Automatic, Vendor::OpenAI), KeyPolicy::VendorKey, "{url}");
            assert!(host_is_azure(url), "{url} is Azure's request format");
            assert_eq!(credential_header_names(url, Api::ChatCompletions), ["api-key"], "{url}");
        }
        // Only the key binding is stricter: a VM's gateway still speaks Azure's format.
        let vm = "https://qagw.eastus.cloudapp.azure.com/v1/chat/completions";
        assert!(host_is_azure(vm) && !host_is_azure_ai_service(vm));
        assert_eq!(credential_header_names(vm, Api::ChatCompletions), ["api-key"]);
        for url in ["https://gw.usgovvirginia.cloudapp.usgovcloudapi.net/v1/chat/completions", "https://evil.azure.us/v1/chat/completions", "https://myco-openai.azure.cn/v1/chat/completions"] {
            assert_eq!(policy(url, ManualKey::Automatic, Vendor::OpenAI), KeyPolicy::UnrecognizedHost, "{url}");
        }
    }

    #[test]
    fn an_explicit_vendor_key_goes_even_to_a_local_endpoint() {
        for v in SELECTABLE {
            for url in [OPENROUTER_URL, ZAI_URL, ANTHROPIC_URL, LOCAL_URL] {
                assert_eq!(policy(url, ManualKey::Vendor(v), v), KeyPolicy::VendorKey, "{v:?} at {url}");
            }
        }
        // None and a model's own key do not depend on the host.
        for url in [OPENAI_URL, OPENROUTER_URL, LOCAL_URL] {
            assert_eq!(policy(url, ManualKey::None, Vendor::OpenAI), KeyPolicy::NoKeySelected);
            assert_eq!(policy(url, ManualKey::Own, Vendor::OpenAI), KeyPolicy::ModelKey);
        }
        assert_eq!(key_policy("", Api::AppleIntelligence, KeyChoice { key: ManualKey::Vendor(Vendor::OpenAI), vendor: Vendor::Apple }), KeyPolicy::OnDevice);
        assert_eq!(KeyChoice { key: ManualKey::Vendor(Vendor::XAI), vendor: Vendor::OpenAI }.key_vendor(), Vendor::XAI);
        assert_eq!(KeyChoice { key: ManualKey::Own, vendor: Vendor::OpenAI }.key_vendor(), Vendor::OpenAI);
    }

    #[test]
    fn an_ollama_key_is_not_host_bound() {
        let ollama = KeyChoice::automatic(Vendor::Llama);
        assert_eq!(key_policy("https://ollama.example.com/api/chat", Api::Llama, ollama), KeyPolicy::VendorKey);
        // A model merely named like Llama at a gateway is not an Ollama server.
        assert_eq!(key_policy(OPENROUTER_URL, Api::ChatCompletions, ollama), KeyPolicy::UnrecognizedHost);
    }

    #[test]
    fn a_base_url_gets_the_api_endpoint() {
        let url = |u: &str, a: Api| endpoint_for(u, a);
        // The API's endpoint is added to a bare host, a version segment and a gateway base.
        assert_eq!(url("http://10.20.20.100:8000/v1/", Api::Anthropic), "http://10.20.20.100:8000/v1/messages");
        assert_eq!(url("http://localhost:8000/v1", Api::ChatCompletions), "http://localhost:8000/v1/chat/completions");
        assert_eq!(url("https://api.z.ai/api/paas/v4/", Api::ChatCompletions), "https://api.z.ai/api/paas/v4/chat/completions");
        assert_eq!(url("http://localhost:8000/v1", Api::Completions), "http://localhost:8000/v1/completions");
        assert_eq!(url("http://localhost:8000/v1", Api::Responses), "http://localhost:8000/v1/responses");
        assert_eq!(url("http://localhost:8000/v1", Api::EarlyO1), "http://localhost:8000/v1/chat/completions");
        assert_eq!(url("http://localhost:8000/v1", Api::DeepSeek), "http://localhost:8000/v1/chat/completions");
        assert_eq!(url("http://localhost:8000", Api::ChatCompletions), "http://localhost:8000/v1/chat/completions");
        assert_eq!(url("http://localhost:8000/", Api::Anthropic), "http://localhost:8000/v1/messages");
        assert_eq!(url("https://api.deepseek.com", Api::DeepSeek), "https://api.deepseek.com/v1/chat/completions");
        assert_eq!(url("http://localhost:11434", Api::Llama), "http://localhost:11434/api/chat");
        assert_eq!(url("https://api.z.ai/api/anthropic", Api::Anthropic), "https://api.z.ai/api/anthropic/v1/messages");
        assert_eq!(url("https://api.deepseek.com/anthropic/", Api::Anthropic), "https://api.deepseek.com/anthropic/v1/messages");
        assert_eq!(url("https://generativelanguage.googleapis.com/v1beta/openai/", Api::ChatCompletions), "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions");
        assert_eq!(url("https://host/openai", Api::Responses), "https://host/openai/responses");
        assert_eq!(url("https://host/v1beta", Api::ChatCompletions), "https://host/v1beta/chat/completions");
        assert_eq!(url("https://host/v2alpha/", Api::Anthropic), "https://host/v2alpha/messages");
        assert_eq!(url("https://host/v1beta2", Api::ChatCompletions), "https://host/v1beta2/chat/completions");
        // A scheme-less URL is taken as http.
        assert_eq!(url("localhost:8000/v1", Api::ChatCompletions), "http://localhost:8000/v1/chat/completions");
        assert_eq!(url("localhost:8000", Api::Anthropic), "http://localhost:8000/v1/messages");
        assert_eq!(url("localhost:11434", Api::Llama), "http://localhost:11434/api/chat");
        assert_eq!(url("10.20.20.100:8000/v1/chat/completions", Api::ChatCompletions), "http://10.20.20.100:8000/v1/chat/completions");
        // The query, userinfo and an IPv6 host survive.
        assert_eq!(url("https://host/v1?api-version=1", Api::ChatCompletions), "https://host/v1/chat/completions?api-version=1");
        assert_eq!(url("http://user:pass@host:8000/v1", Api::ChatCompletions), "http://user:pass@host:8000/v1/chat/completions");
        assert_eq!(url("http://[::1]:8000/v1", Api::Anthropic), "http://[::1]:8000/v1/messages");
        // Full endpoints and paths nobody recognizes are sent as typed.
        for (u, a) in [
            ("https://api.openai.com/v1/chat/completions", Api::ChatCompletions),
            ("https://api.openai.com/v1/responses", Api::Responses),
            ("https://api.anthropic.com/v1/messages", Api::Anthropic),
            ("https://api.deepseek.com/chat/completions", Api::DeepSeek),
            ("http://localhost:11434/api/chat", Api::Llama),
            ("https://api.minimax.io/v1/text/chatcompletion_v2", Api::ChatCompletions),
            ("https://x.openai.azure.com/openai/deployments/gpt/chat/completions?api-version=2024-10-21", Api::ChatCompletions),
            ("https://x.openai.azure.com/openai/deployments/gpt", Api::ChatCompletions),
            ("https://proxy.example.com/llm", Api::ChatCompletions),
            // Ollama's /v1 is its OpenAI shim, not a base for the native API.
            ("http://localhost:11434/v1", Api::Llama),
            ("https://host/dev", Api::ChatCompletions),
            ("https://host/v1gamma", Api::ChatCompletions),
            ("https://host/vbeta", Api::ChatCompletions),
            // A gateway base is a base only for its own API family.
            ("https://host/anthropic", Api::ChatCompletions),
            ("https://host/openai", Api::Anthropic),
            ("http://localhost:11434/openai", Api::Llama),
            // Gemini's URL, and any {{MODEL}} template, are never completed.
            ("https://generativelanguage.googleapis.com/v1beta/models/{{MODEL}}", Api::Gemini),
            ("https://host/v1/{{MODEL}}", Api::ChatCompletions),
        ] {
            assert_eq!(url(u, a), u, "{u} {a:?}");
        }
    }

    #[test]
    fn credential_headers_follow_iterm2() {
        let openai = "https://api.openai.com/v1/responses";
        let azure = "https://x.openai.azure.com/openai/deployments/d/chat/completions";
        let anthropic = "https://api.anthropic.com/v1/messages";
        let gemini = "https://generativelanguage.googleapis.com/v1beta";
        let llama = "http://localhost:11434/api/chat";
        assert_eq!(auth_headers(openai, Api::Responses, " k "), h(&[("Authorization", "Bearer k")]));
        assert_eq!(auth_headers(azure, Api::ChatCompletions, "k"), h(&[("api-key", "k")]));
        assert_eq!(auth_headers(anthropic, Api::Anthropic, "k\n"), h(&[("x-api-key", "k"), ("anthropic-version", "2023-06-01")]));
        assert_eq!(auth_headers(gemini, Api::Gemini, "k"), h(&[]));
        assert_eq!(auth_headers(llama, Api::Llama, "k"), h(&[]));
        assert_eq!(auth_headers("", Api::AppleIntelligence, "k"), h(&[]));
        assert_eq!(credential_header_names(openai, Api::Responses), ["Authorization"]);
        assert_eq!(credential_header_names(azure, Api::ChatCompletions), ["api-key"]);
        assert_eq!(credential_header_names(anthropic, Api::Anthropic), ["x-api-key"]);
        assert!(credential_header_names(gemini, Api::Gemini).is_empty());
        assert!(credential_header_names(llama, Api::Llama).is_empty());
        assert!(credential_header_names("", Api::AppleIntelligence).is_empty());
        for api in [Api::DeepSeek, Api::Completions, Api::EarlyO1] {
            assert_eq!(auth_headers(openai, api, "k"), auth_headers(openai, Api::ChatCompletions, "k"));
            assert_eq!(auth_headers(azure, api, "k"), auth_headers(azure, Api::ChatCompletions, "k"));
            assert_eq!(credential_header_names(openai, api), ["Authorization"]);
            assert_eq!(credential_header_names(azure, api), ["api-key"]);
        }
        assert_eq!(COMMON_CREDENTIAL_HEADERS, ["Authorization", "Proxy-Authorization", "X-Api-Key", "Api-Key", "X-Auth-Token", "X-Access-Token"]);
    }

    #[test]
    fn custom_headers_follow_iterm2() {
        assert!(header_name_valid("X-Api_Key.1~"));
        assert!(!header_name_valid(""));
        assert!(!header_name_valid("Bad Name"));
        assert!(!header_name_valid("a:b"));
        assert!(!header_name_valid("caf\u{e9}"));
        assert!(header_value_valid("a b"));
        assert!(!header_value_valid("a\rb"));
        assert!(!header_value_valid("a\nb"));
        assert!(!header_value_valid("a\0b"));
        assert!(header_value_valid(""));
        let base = h(&[("Authorization", "Bearer k"), ("Content-Type", "application/json")]);
        let custom = h(&[("authorization", "Token t"), ("Bad Name", "x"), ("X-V", "a\nb"), ("X-A", "1")]);
        assert_eq!(
            merged_headers(&base, &custom),
            h(&[("Content-Type", "application/json"), ("authorization", "Token t"), ("X-A", "1")])
        );
        assert_eq!(merged_headers(&base, &[]), base);
    }

    #[test]
    fn withheld_key_advice_follows_iterm2() {
        let local = "http://localhost:1234/v1/chat/completions";
        let auto = KeyChoice::automatic(Vendor::OpenAI);
        let named = "Termurion did not send an API key with this request. If this endpoint requires authentication, add the header \u{201c}Authorization\u{201d} under \u{201c}Custom headers\u{201d}.";
        let generic = "Termurion did not send an API key with this request. If this endpoint requires authentication, add the header it expects under \u{201c}Custom headers\u{201d}.";
        assert_eq!(withheld_key_hint(local, Api::ChatCompletions, &[], auto).as_deref(), Some(named));
        assert_eq!(self_hosted_hint("Authorization"), named);
        assert_eq!(SELF_HOSTED_HINT_GENERIC, generic);
        assert_eq!(withheld_key_hint(local, Api::ChatCompletions, &h(&[("x-api-key", "k")]), auto), None);
        assert_eq!(withheld_key_hint(local, Api::ChatCompletions, &h(&[("X-Request-Id", "1")]), auto).as_deref(), Some(named));
        assert_eq!(withheld_key_hint(local, Api::ChatCompletions, &h(&[("Authorization", "a\nb")]), auto).as_deref(), Some(named));
        assert_eq!(withheld_key_hint(local, Api::ChatCompletions, &h(&[("Proxy-Authorization", "")]), auto), None);
        assert_eq!(withheld_key_hint("http://localhost:11434/api/chat", Api::Llama, &[], KeyChoice::automatic(Vendor::Llama)).as_deref(), Some(generic));
        assert_eq!(
            withheld_key_hint("http://10.0.0.2/v1/messages", Api::Anthropic, &[], KeyChoice::automatic(Vendor::Anthropic)).as_deref(),
            Some(self_hosted_hint("x-api-key").as_str())
        );
        assert_eq!(withheld_key_hint("https://api.openai.com/v1/responses", Api::Responses, &[], auto), None);
        assert_eq!(withheld_key_hint("", Api::AppleIntelligence, &[], auto), None);

        assert!(looks_like_auth_failure("HTTP status 401"));
        assert!(looks_like_auth_failure("Invalid API Key"));
        assert!(looks_like_auth_failure("FORBIDDEN"));
        assert!(!looks_like_auth_failure("Connection refused"));

        assert_eq!(amended("Unauthorized", "", local, Api::ChatCompletions, &[], auto), format!("Unauthorized\n\n{named}"));
        assert_eq!(amended("", "status 403", local, Api::ChatCompletions, &[], auto), named);
        assert_eq!(amended("model not found", "status 404", local, Api::ChatCompletions, &[], auto), "model not found");

        // A gateway that got no key says why, and where to choose one; a header it will carry
        // that looks like a credential ends the advice.
        let hint = withheld_key_hint(OPENROUTER_URL, Api::ChatCompletions, &[], auto).expect("advice for a gateway");
        assert_eq!(hint, GATEWAY_KEY_WITHHELD_HINT);
        assert_ne!(Some(hint.as_str()), withheld_key_hint(local, Api::ChatCompletions, &[], auto).as_deref(), "not the local-endpoint advice");
        assert!(hint.contains("\u{201c}API key\u{201d}") && hint.contains("\u{201c}Manage AI Models\u{201d}"));
        assert_eq!(withheld_key_hint(OPENROUTER_URL, Api::ChatCompletions, &h(&[("Authorization", "Bearer gw")]), auto), None);
        let advice = amended("Error from openrouter.ai: HTTP request failed with status 401.", "HTTP request failed with status 401.", OPENROUTER_URL, Api::ChatCompletions, &[], auto);
        assert!(advice.ends_with(&hint), "{advice}");
        // The vendor's own name over plain http: told apart from a gateway.
        let http = withheld_key_hint("http://api.openai.com/v1/chat/completions", Api::ChatCompletions, &[], auto);
        assert_eq!(http.as_deref(), Some(PLAIN_HTTP_KEY_WITHHELD_HINT));
        assert!(own_host_over_http(Vendor::OpenAI, "http://api.openai.com/v1") && own_host_over_http(Vendor::XAI, "http://us.api.x.ai/v1"));
        assert!(!own_host_over_http(Vendor::OpenAI, "https://api.openai.com/v1") && !own_host_over_http(Vendor::OpenAI, "http://api.openai.com.evil.example/v1") && !own_host_over_http(Vendor::OpenAI, "http://openrouter.ai/v1"));
        // An explicit choice sends a key, so there is nothing to explain; None explains itself.
        let chosen = KeyChoice { key: ManualKey::Vendor(Vendor::OpenAI), vendor: Vendor::OpenAI };
        assert_eq!(withheld_key_hint(OPENROUTER_URL, Api::ChatCompletions, &[], chosen), None);
        let none = KeyChoice { key: ManualKey::None, vendor: Vendor::OpenAI };
        assert_eq!(withheld_key_hint(OPENROUTER_URL, Api::ChatCompletions, &[], none).as_deref(), Some(self_hosted_hint("Authorization").as_str()));
    }
}
