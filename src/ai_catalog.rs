//! The AI model catalog: iTerm2's `ai-models.json` bundled at build time and optionally
//! refreshed from `AiModelCatalogURL` into `ai-models-cached.json`, decoded fail-safe as
//! `AITerm/AIModelCatalog.swift` does, with the default, recommended and economy models.

use crate::ai_settings::{Api, ManualKey, Vendor};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

/// iTerm2's catalog, byte for byte.
pub const BUNDLED_JSON: &str = include_str!("../resources/ai/ai-models.json");
/// Maximum allowed catalog JSON size (1 MiB).
pub const MAX_CATALOG_BYTES: usize = 1024 * 1024;
/// Maximum number of model entries permitted in one catalog manifest.
pub const MAX_CATALOG_MODELS: usize = 512;
/// Cached catalog filename inside `platform::paths::data_dir()`.
pub const CACHE_FILE: &str = "ai-models-cached.json";
/// Automatic catalog update interval in seconds (24 hours).
pub const UPDATE_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// A model capability (`AIMetadata.Model.Feature`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Feature {
    FunctionCalling,
    Streaming,
    HostedFileSearch,
    HostedWebSearch,
    HostedCodeInterpreter,
    ConfigurableThinking,
    Vision,
}

/// iTerm2's `VectorStoreConfig`, stored as `AIVectorStore`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorStore {
    Disabled,
    OpenAI,
}

impl VectorStore {
    pub fn raw(self) -> i64 {
        self as i64
    }

    pub fn from_raw(v: i64) -> Option<VectorStore> {
        match v {
            0 => Some(VectorStore::Disabled),
            1 => Some(VectorStore::OpenAI),
            _ => None,
        }
    }
}

/// A reasoning effort (`AITerm/AIReasoningTypes.swift:19-26`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl Effort {
    /// The wire string (`AIReasoningEffort`'s raw value).
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::None => "none",
            Effort::Minimal => "minimal",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
        }
    }
}

/// A Responses API service tier (`AITerm/AIReasoningTypes.swift:28-33`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceTier {
    Auto,
    Default,
    Flex,
    Priority,
}

impl ServiceTier {
    /// The wire string (`AIServiceTier`'s raw value).
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceTier::Auto => "auto",
            ServiceTier::Default => "default",
            ServiceTier::Flex => "flex",
            ServiceTier::Priority => "priority",
        }
    }
}

/// One catalog model (`AIMetadata.Model`).
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub name: String,
    pub vendor: Vendor,
    pub api: Api,
    pub url: String,
    pub context_window_tokens: i64,
    pub max_response_tokens: i64,
    pub features: BTreeSet<Feature>,
    pub vector_store: VectorStore,
    pub supports_temperature: bool,
    pub recommended: bool,
    pub fixture_exempt: bool,
    pub economy_model: Option<String>,
    pub thinking_off_effort: Effort,
    pub thinking_on_effort: Effort,
    pub reasoning_efforts: Vec<Effort>,
    pub service_tiers: Vec<ServiceTier>,
    /// The model id sent on the wire when it differs from `name` (a disambiguated dynamic
    /// Ollama tag, `AM:210-218`); None for every catalog entry.
    pub wire_model_name: Option<String>,
    /// Headers merged into every request to this model (`AM:220-225`), in order; empty for
    /// every catalog entry.
    pub custom_headers: Vec<(String, String)>,
    /// Which key authorizes the model: always Automatic for a catalog model, the person's choice
    /// for a manual one.
    pub credential: ManualKey,
    /// The manual configuration this model came from; names its own key when `credential` is
    /// `Own`. None for a catalog or legacy model.
    pub config_id: Option<String>,
    /// Set up by hand (a manual configuration or the legacy single model), not from the catalog or
    /// discovered: its vendor is a guess, so a chat pinned to it is stamped apart (`pin_stamp`).
    pub manual: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Catalog {
    pub version: i64,
    pub models: Vec<Model>,
}

impl Catalog {
    /// The first entry (`AM:148`); a parsed catalog is never empty.
    pub fn default_model(&self) -> &Model {
        &self.models[0]
    }

    /// The vendor's flagged entry, else its first (`CAT:121-128`).
    pub fn recommended(&self, v: Vendor) -> Option<&Model> {
        let mut of_vendor = self.models.iter().filter(|m| m.vendor == v);
        let first = of_vendor.clone().next();
        of_vendor.find(|m| m.recommended).or(first)
    }

    /// The first entry with this name.
    pub fn named(&self, name: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.name == name)
    }

    /// The cheaper model for low-stakes work (`AM:269-301`): only the model's own pointer picks
    /// one, so a manual model sharing a catalog name never borrows that entry's economy model
    /// (its gateway may serve only the model it was set up for). The result keeps the model's
    /// transport and auth (url, api, vendor, headers, key choice and configuration id), so a key
    /// configured for a proxy never goes to the vendor's public host and the cheaper request is
    /// authorized the way the configured one is.
    pub fn economy_for(&self, model: &Model) -> Option<Model> {
        let name = model.economy_model.clone()?;
        let mut economy = self.named(&name)?.clone();
        economy.url = model.url.clone();
        economy.api = model.api;
        economy.vendor = model.vendor;
        economy.custom_headers = model.custom_headers.clone();
        economy.credential = model.credential;
        economy.config_id = model.config_id.clone();
        Some(economy)
    }
}

/// The file as Swift's `Decodable` sees it (`CAT:196-217`): a missing or mistyped required field
/// fails the whole file; enum-like values stay strings so an unknown one is skipped later.
#[derive(Deserialize)]
struct CatalogDto {
    version: i64,
    models: Vec<ModelDto>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelDto {
    name: String,
    vendor: String,
    api: String,
    url: String,
    context_window_tokens: i64,
    max_response_tokens: i64,
    features: Vec<String>,
    vector_store: Option<String>,
    supports_temperature: Option<bool>,
    recommended: Option<bool>,
    fixture_exempt: Option<bool>,
    economy_model: Option<String>,
    thinking_off_effort: Option<String>,
    thinking_on_effort: Option<String>,
    reasoning_efforts: Option<Vec<String>>,
    service_tiers: Option<Vec<String>>,
}

impl ModelDto {
    /// `CAT:219-245`: None when the api or vendor is unknown to this build.
    fn to_model(&self) -> Option<Model> {
        let api = api_case(&self.api)?;
        let vendor = vendor_case(&self.vendor)?;
        Some(Model {
            name: self.name.clone(),
            vendor,
            api,
            url: self.url.clone(),
            context_window_tokens: self.context_window_tokens,
            max_response_tokens: self.max_response_tokens,
            features: self.features.iter().filter_map(|f| feature_case(f)).collect(),
            vector_store: if self.vector_store.as_deref() == Some("openAI") { VectorStore::OpenAI } else { VectorStore::Disabled },
            supports_temperature: self.supports_temperature.unwrap_or(true),
            recommended: self.recommended.unwrap_or(false),
            fixture_exempt: self.fixture_exempt.unwrap_or(false),
            economy_model: self.economy_model.clone(),
            thinking_off_effort: self.thinking_off_effort.as_deref().and_then(effort_case).unwrap_or(Effort::Low),
            thinking_on_effort: self.thinking_on_effort.as_deref().and_then(effort_case).unwrap_or(Effort::Medium),
            reasoning_efforts: self.reasoning_efforts.iter().flatten().filter_map(|e| effort_case(e)).collect(),
            service_tiers: self.service_tiers.iter().flatten().filter_map(|t| tier_case(t)).collect(),
            wire_model_name: None,
            custom_headers: Vec::new(),
            credential: ManualKey::Automatic,
            config_id: None,
            manual: false,
        })
    }
}

/// `CAT:261-274`.
fn api_case(s: &str) -> Option<Api> {
    Some(match s {
        "completions" => Api::Completions,
        "chatCompletions" => Api::ChatCompletions,
        "responses" => Api::Responses,
        "gemini" => Api::Gemini,
        "earlyO1" => Api::EarlyO1,
        "llama" => Api::Llama,
        "deepSeek" => Api::DeepSeek,
        "anthropic" => Api::Anthropic,
        "appleIntelligence" => Api::AppleIntelligence,
        _ => return None,
    })
}

/// `CAT:276-286`.
fn vendor_case(s: &str) -> Option<Vendor> {
    Some(match s {
        "deepSeek" => Vendor::DeepSeek,
        "gemini" => Vendor::Gemini,
        "openAI" => Vendor::OpenAI,
        "llama" => Vendor::Llama,
        "anthropic" => Vendor::Anthropic,
        "apple" => Vendor::Apple,
        "xAI" => Vendor::XAI,
        _ => return None,
    })
}

/// `CAT:288-301`; others are ignored.
fn feature_case(s: &str) -> Option<Feature> {
    Some(match s {
        "functionCalling" => Feature::FunctionCalling,
        "streaming" => Feature::Streaming,
        "hostedFileSearch" => Feature::HostedFileSearch,
        "hostedWebSearch" => Feature::HostedWebSearch,
        "hostedCodeInterpreter" => Feature::HostedCodeInterpreter,
        "configurableThinking" => Feature::ConfigurableThinking,
        "vision" => Feature::Vision,
        _ => return None,
    })
}

/// `AIReasoningEffort`'s raw values.
fn effort_case(s: &str) -> Option<Effort> {
    Some(match s {
        "none" => Effort::None,
        "minimal" => Effort::Minimal,
        "low" => Effort::Low,
        "medium" => Effort::Medium,
        "high" => Effort::High,
        "xhigh" => Effort::Xhigh,
        _ => return None,
    })
}

/// `AIServiceTier`'s raw values.
fn tier_case(s: &str) -> Option<ServiceTier> {
    Some(match s {
        "auto" => ServiceTier::Auto,
        "default" => ServiceTier::Default,
        "flex" => ServiceTier::Flex,
        "priority" => ServiceTier::Priority,
        _ => return None,
    })
}

/// Decodes a catalog (`CAT:135-149`): entries this build cannot represent are skipped, and a
/// catalog with none left is a failed load.
pub fn parse(json: &str) -> Option<Catalog> {
    let dto: CatalogDto = serde_json::from_str(json).ok()?;
    let models: Vec<Model> = dto.models.iter().filter_map(ModelDto::to_model).collect();
    if models.is_empty() {
        return None;
    }
    Some(Catalog { version: dto.version, models })
}

fn validate_model_url(model: &Model) -> Result<(), String> {
    if model.api == Api::AppleIntelligence && model.url.is_empty() {
        return Ok(());
    }
    if model.url.is_empty() || model.url.len() > 2048 || model.url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("Model {} has an invalid URL.", model.name));
    }
    let Some((_, after_scheme)) = model.url.split_once("://") else {
        return Err(format!("Model {} has an invalid URL.", model.name));
    };
    let authority_end = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    if after_scheme[..authority_end].contains('@') {
        return Err(format!("Model {} URL must not contain userinfo.", model.name));
    }
    let parts = crate::ai_policy::url_parts(&model.url).ok_or_else(|| format!("Model {} has an invalid URL.", model.name))?;
    if !parts.after_host.is_empty() {
        let valid_port = parts
            .after_host
            .strip_prefix(':')
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().ok().filter(|&n| n > 0).is_some());
        if !valid_port {
            return Err(format!("Model {} URL has an invalid port.", model.name));
        }
    }
    if parts.scheme.eq_ignore_ascii_case("https") {
        return Ok(());
    }
    if parts.scheme.eq_ignore_ascii_case("http")
        && model.api == Api::Llama
        && matches!(parts.host.as_str(), "localhost" | "127.0.0.1" | "::1")
    {
        return Ok(());
    }
    Err(format!("Model {} URL must use https://.", model.name))
}

/// Checks a candidate catalog strictly before accepting or caching it: enforces size, version,
/// model count, unique names, token bounds, URL safety, economy pointers/cycles, and
/// single-recommended-per-vendor invariants.
pub fn validate(json: &str) -> Result<Catalog, String> {
    if json.is_empty() {
        return Err("Catalog JSON is empty.".to_string());
    }
    if json.len() > MAX_CATALOG_BYTES {
        return Err(format!("Catalog exceeds maximum size ({MAX_CATALOG_BYTES} bytes)."));
    }
    let dto: CatalogDto = serde_json::from_str(json).map_err(|e| format!("Invalid catalog JSON: {e}"))?;
    if dto.version < 1 {
        return Err("Catalog version must be at least 1.".to_string());
    }
    if dto.models.len() > MAX_CATALOG_MODELS {
        return Err(format!("Catalog exceeds maximum model count ({MAX_CATALOG_MODELS})."));
    }
    let mut seen_names = std::collections::HashSet::new();
    for m in &dto.models {
        if m.name.trim().is_empty() || m.name.len() > 256 || m.name.chars().any(char::is_control) {
            return Err("Catalog model has an invalid name.".to_string());
        }
        if !seen_names.insert(m.name.as_str()) {
            return Err(format!("Catalog declares duplicate model {}.", m.name));
        }
    }
    let mut vendor_by_name: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for m in &dto.models {
        vendor_by_name.entry(m.name.as_str()).or_insert(m.vendor.as_str());
    }
    for m in &dto.models {
        let Some(economy) = m.economy_model.as_deref() else { continue };
        if economy == m.name || vendor_by_name.get(economy) != Some(&m.vendor.as_str()) {
            return Err(format!("Model {} has an invalid economyModel pointer.", m.name));
        }
    }
    let mut recommended = std::collections::HashSet::new();
    for m in dto.models.iter().filter(|m| m.recommended == Some(true)) {
        if !recommended.insert(m.vendor.as_str()) {
            return Err(format!("Multiple recommended models declared for vendor {}.", m.vendor));
        }
    }
    let models: Vec<Model> = dto.models.iter().filter_map(ModelDto::to_model).collect();
    if models.is_empty() {
        return Err("Catalog contains no supported models.".to_string());
    }
    let parsed_by_name: std::collections::HashMap<&str, &Model> = models.iter().map(|m| (m.name.as_str(), m)).collect();
    for m in &models {
        if m.context_window_tokens <= 0 || m.max_response_tokens <= 0 || m.max_response_tokens > m.context_window_tokens {
            return Err(format!("Model {} has invalid token limits.", m.name));
        }
        validate_model_url(m)?;
        if let Some(economy) = m.economy_model.as_deref() {
            let Some(target) = parsed_by_name.get(economy) else {
                return Err(format!("Model {} points to unsupported economyModel {}.", m.name, economy));
            };
            if target.vendor != m.vendor {
                return Err(format!("Model {} has a cross-vendor economyModel pointer.", m.name));
            }
            let mut visited = std::collections::HashSet::new();
            let mut cur = Some(m.name.as_str());
            while let Some(name) = cur {
                if !visited.insert(name) {
                    return Err(format!("Catalog contains an economyModel cycle involving {}.", m.name));
                }
                cur = parsed_by_name.get(name).and_then(|node| node.economy_model.as_deref());
            }
        }
    }
    Ok(Catalog { version: dto.version, models })
}

/// The bundled catalog, decoded once.
pub fn bundled() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| parse(BUNDLED_JSON).expect("resources/ai/ai-models.json must parse; ai_catalog tests check it"))
}

fn active_store() -> &'static RwLock<Arc<Catalog>> {
    static ACTIVE: OnceLock<RwLock<Arc<Catalog>>> = OnceLock::new();
    ACTIVE.get_or_init(|| RwLock::new(Arc::new(bundled().clone())))
}

/// The active AI model catalog (cached update if installed, else bundled).
pub fn catalog() -> Arc<Catalog> {
    active_store().read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn load_cached_into(data_dir: &Path, target: &RwLock<Arc<Catalog>>) -> Option<Arc<Catalog>> {
    let dir = crate::localfs::LocalPath::judge(data_dir)?;
    let file = dir.unfollowed(CACHE_FILE)?;
    let f = crate::localfs::open_unfollowed(&file, |o| {
        o.read(true);
    })
    .ok()?;
    let st = crate::localfs::file_stat(&f).ok()?;
    if !st.is_file || st.is_reparse || st.len > MAX_CATALOG_BYTES as u64 {
        return None;
    }
    let mut buf = Vec::new();
    f.take((MAX_CATALOG_BYTES + 1) as u64).read_to_end(&mut buf).ok()?;
    if buf.len() > MAX_CATALOG_BYTES {
        return None;
    }
    let text = String::from_utf8(buf).ok()?;
    let parsed = validate(&text).ok()?;
    if parsed.version < bundled().version {
        return None;
    }
    let arc = Arc::new(parsed);
    *target.write().unwrap_or_else(|e| e.into_inner()) = arc.clone();
    Some(arc)
}

/// Loads `<data_dir>/ai-models-cached.json` without following symlinks if valid and at least as
/// new as the bundled catalog; silently keeps the bundled catalog otherwise.
pub fn load_cached(data_dir: &Path) -> Option<Arc<Catalog>> {
    load_cached_into(data_dir, active_store())
}

fn install_update_into(data_dir: &Path, json: &str, target: &RwLock<Arc<Catalog>>) -> Result<Arc<Catalog>, String> {
    let parsed = validate(json)?;
    let min_version = bundled().version;
    if parsed.version < min_version {
        return Err(format!("Catalog version {} is older than the bundled version ({min_version}).", parsed.version));
    }
    let dir = crate::localfs::judge_io(data_dir).map_err(|_| "Could not access the AI model catalog cache folder.".to_string())?;
    crate::localfs::create_dir_all(&dir).map_err(|_| "Could not create the AI model catalog cache folder.".to_string())?;
    let tmp_name = format!("{CACHE_FILE}.{}.tmp", uuid::Uuid::new_v4());
    let tmp = dir.unfollowed(&tmp_name).ok_or_else(|| crate::localfs::refused().to_string())?;
    let dest = dir.unfollowed(CACHE_FILE).ok_or_else(|| crate::localfs::refused().to_string())?;
    let written = crate::localfs::create_owner_only(&tmp).and_then(|mut f| {
        f.write_all(json.as_bytes())?;
        f.sync_all()
    });
    if let Err(e) = written {
        let _ = crate::localfs::remove_unfollowed(&tmp);
        return Err(format!("Could not write AI model catalog cache: {e}"));
    }
    if let Err(e) = crate::localfs::rename_unfollowed(&tmp, &dest) {
        let _ = crate::localfs::remove_unfollowed(&tmp);
        return Err(format!("Could not install AI model catalog cache: {e}"));
    }
    let arc = Arc::new(parsed);
    *target.write().unwrap_or_else(|e| e.into_inner()) = arc.clone();
    Ok(arc)
}

/// Validates `json`, atomically writes `<data_dir>/ai-models-cached.json`, and swaps the live
/// catalog in memory immediately without restarting Termurion.
pub fn install_update(data_dir: &Path, json: &str) -> Result<Arc<Catalog>, String> {
    install_update_into(data_dir, json, active_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// A catalog entry with every required field.
    fn entry(name: &str, vendor: &str) -> Value {
        json!({
            "name": name,
            "vendor": vendor,
            "api": "anthropic",
            "url": "https://api.anthropic.com/v1/messages",
            "contextWindowTokens": 1000,
            "maxResponseTokens": 100,
            "features": []
        })
    }

    fn catalog(models: Vec<Value>) -> String {
        json!({ "version": 7, "models": models }).to_string()
    }

    #[test]
    fn bundled_catalog_is_iterm2s() {
        use sha2::{Digest, Sha256};
        assert_eq!(BUNDLED_JSON.len(), 28015);
        let digest: String = Sha256::digest(BUNDLED_JSON.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(digest, "f35f95380de3b48485f6d7cf4c9617d8f0f23ad2378e559c8e0a2b400035e433");
    }

    #[test]
    fn the_catalog_lists_grok() {
        let c = bundled();
        assert_eq!(c.models.len(), 57);
        // The v7 additions are all there, and the recommended ones are the new flagships.
        for name in ["gpt-6.3-astra", "gpt-6.2-astra", "gpt-6.2-sol", "gemini-4-neon", "gemini-4-carbon", "gemini-4-hydrogen", "claude-fable-5-2", "grok-4.7", "grok-4.3"] {
            assert!(c.named(name).is_some(), "{name}");
        }
        let name = |v: Vendor| c.recommended(v).map(|m| m.name.as_str());
        assert_eq!(name(Vendor::OpenAI), Some("gpt-6.3-astra"));
        assert_eq!(name(Vendor::Gemini), Some("gemini-4-neon"));
        assert_eq!(name(Vendor::XAI), Some("grok-4.7"));
        let grok: Vec<&str> = c.models.iter().filter(|m| m.vendor == Vendor::XAI).map(|m| m.name.as_str()).collect();
        assert_eq!(grok, ["grok-4.7", "grok-4.3"]);
        let big = c.named("grok-4.7").unwrap();
        assert_eq!((big.api, big.url.as_str()), (Api::ChatCompletions, "https://api.x.ai/v1/chat/completions"));
        assert_eq!((big.context_window_tokens, big.max_response_tokens), (500_000, 128_000));
        assert_eq!(big.economy_model.as_deref(), Some("grok-4.3"));
        assert_eq!(big.reasoning_efforts, [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh]);
        let small = c.named("grok-4.3").unwrap();
        assert_eq!((small.context_window_tokens, small.thinking_off_effort), (1_000_000, Effort::None));
        assert_eq!(small.reasoning_efforts, [Effort::None, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh]);
        // The economy variant of a Grok model keeps the host it was given.
        let proxied = Model { url: "https://us.api.x.ai/v1/chat/completions".into(), ..big.clone() };
        assert_eq!(c.economy_for(&proxied).map(|m| (m.name, m.url)), Some(("grok-4.3".to_string(), "https://us.api.x.ai/v1/chat/completions".to_string())));
        assert!(validate(BUNDLED_JSON).is_ok());
    }

    #[test]
    fn catalog_is_version_8() {
        assert_eq!(bundled().version, 8);
        assert_eq!(validate(BUNDLED_JSON).map(|c| c.version), Ok(8));
    }

    #[test]
    fn gpt_6_3_astra_is_first_and_recommended() {
        use Feature::*;
        let c = bundled();
        let d = c.default_model();
        assert_eq!(d.name, "gpt-6.3-astra");
        assert_eq!(c.recommended(Vendor::OpenAI).map(|m| m.name.as_str()), Some("gpt-6.3-astra"));
        assert_eq!((d.vendor, d.api, d.url.as_str()), (Vendor::OpenAI, Api::Responses, "https://api.openai.com/v1/responses"));
        assert_eq!((d.context_window_tokens, d.max_response_tokens), (1_050_000, 128_000));
        assert_eq!(d.features, BTreeSet::from([FunctionCalling, HostedFileSearch, HostedWebSearch, Streaming, HostedCodeInterpreter, ConfigurableThinking]));
        assert!(d.fixture_exempt && d.recommended);
        assert_eq!(d.economy_model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(d.reasoning_efforts, [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh]);
        assert_eq!(d.service_tiers, [ServiceTier::Auto, ServiceTier::Default, ServiceTier::Priority]);
        // The model rejects temperature: its request carries none.
        let wire = crate::ai_turn::Wire { token_limit: 128000, response_limit: 8192, zdr: false, ollama_num_ctx: 0, ollama_keep_alive: "30m".into() };
        let hosted = Default::default();
        let messages = [crate::ai_msg::Message::text(crate::ai_msg::Role::User, "hi")];
        let build = crate::ai_turn::Build { model: d, key: "sk-a", messages: &messages, tools: &[], stream: true, hosted: &hosted, previous_response_id: None, should_think: None, effort: None, tier: None, volatile: None, frozen: None, wire: &wire };
        let body = String::from_utf8(crate::ai_turn::Dialect::body(&crate::ai_responses::Responses, &build).unwrap()).unwrap();
        assert!(body.contains("gpt-6.3-astra") && !body.contains("temperature"), "{body}");
    }

    #[test]
    fn retired_models_are_gone() {
        for name in ["gpt-5", "gpt-5-mini", "gpt-5-nano", "o3", "o3-pro", "claude-sonnet-4-5"] {
            assert_eq!(bundled().named(name), None, "{name}");
        }
    }

    #[test]
    fn catalog_decodes_like_iterm2() {
        use Feature::*;
        let c = bundled();
        assert_eq!(c.version, 8);
        assert_eq!(c.models.len(), 57);
        let count = |v: Vendor| c.models.iter().filter(|m| m.vendor == v).count();
        assert_eq!(
            [count(Vendor::OpenAI), count(Vendor::Gemini), count(Vendor::Anthropic), count(Vendor::DeepSeek), count(Vendor::Apple), count(Vendor::Llama), count(Vendor::XAI)],
            [24, 15, 13, 2, 1, 0, 2]
        );
        let openai: Vec<&str> = c.models.iter().filter(|m| m.vendor == Vendor::OpenAI).map(|m| m.name.as_str()).collect();
        assert_eq!(
            openai,
            [
                "gpt-6.3-astra",
                "gpt-6.2-astra",
                "gpt-6.2-sol",
                "gpt-6-astra",
                "gpt-6.1-sol",
                "gpt-6.1-terra",
                "gpt-6-sol",
                "gpt-6-luna",
                "gpt-5.6-sol",
                "gpt-5.6-terra",
                "gpt-5.6-luna",
                "gpt-5.5",
                "gpt-5.5-pro",
                "gpt-5.4",
                "gpt-5.4-pro",
                "gpt-5.4-mini",
                "gpt-5.3-codex",
                "gpt-5.2",
                "gpt-5.2-pro",
                "gpt-5.1",
                "gpt-4.1",
                "gpt-4o",
                "gpt-4o-mini",
                "gpt-4.1-mini"
            ]
        );

        let d = c.default_model();
        assert_eq!(d.name, "gpt-6.3-astra");
        assert_eq!(d.vendor, Vendor::OpenAI);
        assert_eq!(d.api, Api::Responses);
        assert_eq!(d.url, "https://api.openai.com/v1/responses");
        assert_eq!((d.context_window_tokens, d.max_response_tokens), (1050000, 128000));
        assert_eq!(d.features, BTreeSet::from([FunctionCalling, HostedFileSearch, HostedWebSearch, Streaming, HostedCodeInterpreter, ConfigurableThinking]));
        assert_eq!(d.vector_store, VectorStore::Disabled);
        assert!(d.supports_temperature);
        assert!(d.recommended);
        assert!(d.fixture_exempt);
        assert_eq!(d.economy_model.as_deref(), Some("gpt-6-luna"));
        // thinkingOnEffort is absent: the default, Medium.
        assert_eq!((d.thinking_off_effort, d.thinking_on_effort), (Effort::Low, Effort::Medium));
        assert_eq!(d.reasoning_efforts, [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh]);
        assert_eq!(d.service_tiers, [ServiceTier::Auto, ServiceTier::Default, ServiceTier::Priority]);

        let pro = c.named("gpt-5.5-pro").unwrap();
        assert_eq!((pro.thinking_off_effort, pro.thinking_on_effort), (Effort::Medium, Effort::High));
        assert_eq!(pro.reasoning_efforts, [Effort::Medium, Effort::High, Effort::Xhigh]);
        assert_eq!(pro.service_tiers, [ServiceTier::Auto, ServiceTier::Default, ServiceTier::Flex]);

        let four_o = c.named("gpt-4o").unwrap();
        assert!(four_o.reasoning_efforts.is_empty());
        assert!(four_o.service_tiers.is_empty());
        assert_eq!((four_o.thinking_off_effort, four_o.thinking_on_effort), (Effort::Low, Effort::Medium));

        assert_eq!(c.named("gpt-4.1").unwrap().vector_store, VectorStore::OpenAI);
        assert!(!c.named("claude-opus-4-8").unwrap().supports_temperature);
        assert!(c.named("claude-opus-4-6").unwrap().supports_temperature);

        let apple = c.named("apple-on-device").unwrap();
        assert_eq!(apple.vendor, Vendor::Apple);
        assert_eq!(apple.api, Api::AppleIntelligence);
        assert_eq!(apple.url, "");
        assert_eq!((apple.context_window_tokens, apple.max_response_tokens), (8192, 1024));
        assert!(apple.features.is_empty());

        let mini = c.named("gpt-4o-mini").unwrap();
        assert_eq!((mini.context_window_tokens, mini.max_response_tokens), (128000, 16384));
        assert_eq!(c.named("gemini-3.7-flash").unwrap().url, "https://generativelanguage.googleapis.com/v1beta/models/{{MODEL}}");
        assert_eq!(c.named("no-such-model"), None);

        assert_eq!(VectorStore::Disabled.raw(), 0);
        assert_eq!(VectorStore::OpenAI.raw(), 1);
        assert_eq!(VectorStore::from_raw(1), Some(VectorStore::OpenAI));
        assert_eq!(VectorStore::from_raw(0), Some(VectorStore::Disabled));
        assert_eq!(VectorStore::from_raw(2), None);
    }

    #[test]
    fn recommended_follows_iterm2() {
        let c = bundled();
        let name = |v: Vendor| c.recommended(v).map(|m| m.name.as_str());
        assert_eq!(name(Vendor::OpenAI), Some("gpt-6.3-astra"));
        assert_eq!(name(Vendor::Anthropic), Some("claude-opus-5-5"));
        assert_eq!(name(Vendor::Gemini), Some("gemini-4-neon"));
        assert_eq!(name(Vendor::DeepSeek), Some("deepseek-flash"));
        assert_eq!(name(Vendor::XAI), Some("grok-4.7"));
        assert_eq!(name(Vendor::Apple), Some("apple-on-device"));
        assert_eq!(name(Vendor::Llama), None);

        // No flagged entry: the vendor's first.
        let two = parse(&catalog(vec![entry("a", "anthropic"), entry("b", "anthropic")])).unwrap();
        assert_eq!(two.recommended(Vendor::Anthropic).map(|m| m.name.as_str()), Some("a"));
        // A flagged entry wins over an earlier one.
        let mut b = entry("b", "anthropic");
        b["recommended"] = json!(true);
        let flagged = parse(&catalog(vec![entry("a", "anthropic"), b])).unwrap();
        assert_eq!(flagged.recommended(Vendor::Anthropic).map(|m| m.name.as_str()), Some("b"));
    }

    #[test]
    fn economy_keeps_the_transport() {
        let c = bundled();
        let haiku = c.economy_for(c.named("claude-opus-4-8").unwrap()).unwrap();
        assert_eq!(haiku.name, "claude-haiku-5-5");
        assert_eq!(haiku.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(haiku.api, Api::Anthropic);

        // A catalog model pointed at a proxy keeps the proxy.
        let mut proxied = c.named("gpt-5.1").unwrap().clone();
        proxied.url = "https://proxy.example/v1/chat".to_string();
        proxied.api = Api::ChatCompletions;
        let e = c.economy_for(&proxied).unwrap();
        assert_eq!(e.name, "gpt-6-luna");
        assert_eq!(e.url, "https://proxy.example/v1/chat");
        assert_eq!(e.api, Api::ChatCompletions);

        // No pointer and no catalog twin.
        let mut other = c.named("gpt-5.1").unwrap().clone();
        other.name = "my-proxy".to_string();
        other.economy_model = None;
        assert_eq!(c.economy_for(&other), None);
        // The economy model has none of its own.
        assert_eq!(c.economy_for(c.named("gpt-6-luna").unwrap()), None);
        // A manual model with a catalog name has no pointer of its own, so it gets none.
        let mut manual = c.named("gpt-5.1").unwrap().clone();
        manual.economy_model = None;
        assert_eq!(c.economy_for(&manual), None);
        // A pointer to a missing model gives none.
        manual.economy_model = Some("gone".to_string());
        assert_eq!(c.economy_for(&manual), None);

        // The economy request is authorized as the configured model is.
        let mut gateway = c.named("gpt-5.1").unwrap().clone();
        gateway.url = "https://gw.example/v1/chat/completions".into();
        gateway.vendor = Vendor::Anthropic;
        gateway.custom_headers = vec![("X-Team".into(), "blue".into())];
        gateway.credential = ManualKey::Own;
        gateway.config_id = Some("ID-1".into());
        let e = c.economy_for(&gateway).unwrap();
        assert_eq!((e.vendor, e.custom_headers.len(), e.credential, e.config_id.as_deref()), (Vendor::Anthropic, 1, ManualKey::Own, Some("ID-1")));
    }

    #[test]
    fn the_economy_model_keeps_the_manual_models_auth() {
        let c = bundled();
        // A manual model that carries a catalog model's pointer keeps its gateway, headers and key
        // choice on the cheaper request, so the safety check is not answered 401.
        let mut manual = c.named("claude-opus-4-8").unwrap().clone();
        manual.url = "https://gw.example/anthropic/v1/messages".into();
        manual.custom_headers = vec![("Authorization".into(), "Bearer gw".into())];
        manual.credential = ManualKey::None;
        manual.config_id = Some("CFG-1".into());
        let e = c.economy_for(&manual).unwrap();
        assert_eq!(e.name, "claude-haiku-5-5");
        assert_eq!(e.url, "https://gw.example/anthropic/v1/messages");
        assert_eq!(e.custom_headers, [("Authorization".to_string(), "Bearer gw".to_string())]);
        assert_eq!((e.credential, e.config_id.as_deref()), (ManualKey::None, Some("CFG-1")));
        // A model with no pointer of its own gets none, even with a catalog model's name.
        let mut bare = manual.clone();
        bare.economy_model = None;
        assert_eq!(c.economy_for(&bare), None);
    }

    #[test]
    fn catalog_models_have_no_wire_extras() {
        for m in &bundled().models {
            assert_eq!(m.wire_model_name, None, "{}", m.name);
            assert!(m.custom_headers.is_empty(), "{}", m.name);
            // A catalog model sends its vendor's key to its vendor's host: Automatic, no own key.
            assert_eq!((m.credential, m.config_id.as_deref()), (ManualKey::Automatic, None), "{}", m.name);
        }
    }

    #[test]
    fn fail_safe_decoding_follows_iterm2() {
        let valid = entry("valid", "anthropic");
        let mut future_api = entry("future", "anthropic");
        future_api["api"] = json!("futureApi");
        let mistral = entry("mistral", "mistral");
        let mut odd = entry("odd", "anthropic");
        odd["features"] = json!(["streaming", "teleport"]);
        odd["vectorStore"] = json!("weird");
        odd["thinkingOffEffort"] = json!("ultra");
        odd["reasoningEfforts"] = json!(["low", "ultra"]);
        odd["serviceTiers"] = json!(["auto", "gold"]);
        let mut vision = entry("seeing", "gemini");
        vision["features"] = json!(["vision"]);
        let c = parse(&catalog(vec![valid.clone(), future_api.clone(), mistral.clone(), odd, vision])).unwrap();
        assert_eq!(c.version, 7);
        let names: Vec<&str> = c.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["valid", "odd", "seeing"]);
        let odd = c.named("odd").unwrap();
        assert_eq!(odd.features, BTreeSet::from([Feature::Streaming]));
        assert_eq!(odd.vector_store, VectorStore::Disabled);
        assert_eq!(odd.thinking_off_effort, Effort::Low);
        assert_eq!(odd.reasoning_efforts, [Effort::Low]);
        assert_eq!(odd.service_tiers, [ServiceTier::Auto]);
        assert_eq!(c.named("seeing").unwrap().features, BTreeSet::from([Feature::Vision]));
        // Optional fields absent: iTerm2's defaults.
        let v = c.named("valid").unwrap();
        assert!(v.supports_temperature && !v.recommended && !v.fixture_exempt);
        assert_eq!(v.economy_model, None);

        // Only skipped entries: a failed load.
        assert_eq!(parse(&catalog(vec![future_api, mistral])), None);
        // A missing required field fails the whole file.
        for field in ["name", "url", "features", "contextWindowTokens"] {
            let mut broken = entry("broken", "anthropic");
            broken.as_object_mut().unwrap().remove(field);
            assert_eq!(parse(&catalog(vec![valid.clone(), broken])), None, "{field}");
        }
        assert_eq!(parse("x"), None);
    }

    #[test]
    fn validate_follows_iterm2() {
        assert_eq!(validate(BUNDLED_JSON).map(|c| c.version), Ok(8));
        let with_economy = |economy: &str| {
            let mut a = entry("a", "anthropic");
            a["economyModel"] = json!(economy);
            catalog(vec![a, entry("b", "anthropic"), entry("g", "gemini")])
        };
        assert_eq!(validate(&with_economy("b")).map(|c| c.version), Ok(7));
        assert!(validate(&with_economy("a")).is_err());
        assert!(validate(&with_economy("g")).is_err());
        assert!(validate(&with_economy("missing")).is_err());

        let mut a = entry("a", "anthropic");
        a["recommended"] = json!(true);
        let mut b = entry("b", "anthropic");
        b["recommended"] = json!(true);
        assert!(validate(&catalog(vec![a.clone(), b])).is_err());
        let mut g = entry("g", "gemini");
        g["recommended"] = json!(true);
        assert_eq!(validate(&catalog(vec![a, g])).map(|c| c.version), Ok(7));

        assert_eq!(validate(&catalog(vec![entry("m", "mistral"), entry("a", "anthropic")])).map(|c| c.version), Ok(7));
        assert!(validate(&catalog(vec![entry("m", "mistral")])).is_err());
        assert!(validate("x").is_err());
    }

    #[test]
    fn dist_manifest_matches_bundled_and_validates() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest_path = crate::localfs::judge(root.join("dist/downloads/ai/manifest.json")).expect("manifest path must judge");
        let text = crate::localfs::read_to_string(&manifest_path).expect("dist/downloads/ai/manifest.json must exist");
        assert_eq!(text, BUNDLED_JSON);
        let cat = validate(&text).expect("dist/downloads/ai/manifest.json must validate");
        assert!(cat.version >= bundled().version);
    }

    #[test]
    fn validate_rejects_malformed_oversized_and_unsafe_catalogs() {
        assert!(validate("").is_err());
        assert!(validate(&" ".repeat(MAX_CATALOG_BYTES + 1)).is_err());

        let bad_ver = json!({ "version": 0, "models": [entry("a", "anthropic")] }).to_string();
        assert!(validate(&bad_ver).is_err());

        for bad_name in ["", "   ", "bad\nname", &"a".repeat(257)] {
            assert!(validate(&catalog(vec![entry(bad_name, "anthropic")])).is_err(), "{bad_name:?}");
        }

        let mut zero_ctx = entry("a", "anthropic");
        zero_ctx["contextWindowTokens"] = json!(0);
        assert!(validate(&catalog(vec![zero_ctx])).is_err());

        let mut zero_resp = entry("a", "anthropic");
        zero_resp["maxResponseTokens"] = json!(0);
        assert!(validate(&catalog(vec![zero_resp])).is_err());

        let mut resp_over_ctx = entry("a", "anthropic");
        resp_over_ctx["contextWindowTokens"] = json!(1000);
        resp_over_ctx["maxResponseTokens"] = json!(1001);
        assert!(validate(&catalog(vec![resp_over_ctx])).is_err());

        // Too many models rejected.
        let many: Vec<Value> = (0..=MAX_CATALOG_MODELS).map(|i| entry(&format!("m-{i}"), "anthropic")).collect();
        assert!(validate(&catalog(many)).is_err());

        // Duplicate model names rejected.
        assert!(validate(&catalog(vec![entry("dup", "anthropic"), entry("dup", "anthropic")])).is_err());

        // Economy pointer to an unsupported (dropped) API is rejected.
        let mut main_m = entry("main", "anthropic");
        main_m["economyModel"] = json!("future");
        let mut future_econ = entry("future", "anthropic");
        future_econ["api"] = json!("futureApi");
        assert!(validate(&catalog(vec![main_m, future_econ])).is_err());

        // Economy cycles of length 2 and 3 are rejected.
        let mut c1 = entry("c1", "anthropic");
        c1["economyModel"] = json!("c2");
        let mut c2 = entry("c2", "anthropic");
        c2["economyModel"] = json!("c1");
        assert!(validate(&catalog(vec![c1, c2])).is_err());

        let mut k1 = entry("k1", "anthropic");
        k1["economyModel"] = json!("k2");
        let mut k2 = entry("k2", "anthropic");
        k2["economyModel"] = json!("k3");
        let mut k3 = entry("k3", "anthropic");
        k3["economyModel"] = json!("k1");
        assert!(validate(&catalog(vec![k1, k2, k3])).is_err());

        for bad_url in [
            "",
            "http://api.anthropic.com/v1/messages",
            "http://localhost:11434/v1/messages",
            "file:///etc/passwd",
            "https://user:pass@api.anthropic.com/v1/messages",
            "https://api.anthropic.com:notaport/v1/messages",
            "https://api.anthropic.com:0/v1/messages",
            "https://api.anthropic.com/v1\n/messages",
            "http://localhost.evil.com/api/chat",
            "https://./v1/messages",
        ] {
            let mut m = entry("a", "anthropic");
            m["url"] = json!(bad_url);
            assert!(validate(&catalog(vec![m])).is_err(), "{bad_url}");
        }

        for loopback in ["http://localhost:11434/api/chat", "http://127.0.0.1:11434/api/chat", "http://[::1]:11434/api/chat"] {
            let mut m = entry("local", "llama");
            m["api"] = json!("llama");
            m["url"] = json!(loopback);
            assert!(validate(&catalog(vec![m])).is_ok(), "{loopback}");
        }
    }

    #[test]
    fn cached_catalog_loads_atomically_and_refuses_symlinks_and_downgrades() {
        let td = crate::test_tmp::TempDir::new("ai-catalog-cache");
        let store = RwLock::new(Arc::new(bundled().clone()));

        assert!(load_cached_into(td.path(), &store).is_none());

        let mut m = entry("v9-model", "anthropic");
        m["recommended"] = json!(true);
        let v9 = json!({ "version": bundled().version + 2, "models": [m] }).to_string();
        let installed = install_update_into(td.path(), &v9, &store).expect("install v9");
        assert_eq!(installed.version, bundled().version + 2);
        assert!(store.read().unwrap().named("v9-model").is_some());

        // Validation failure leaves existing cache and active catalog untouched.
        assert!(install_update_into(td.path(), "{not json", &store).is_err());
        assert_eq!(store.read().unwrap().version, bundled().version + 2);

        // Downgrade below bundled version is refused and leaves cache untouched.
        let downgrade = json!({ "version": 1, "models": [entry("old", "anthropic")] }).to_string();
        assert!(install_update_into(td.path(), &downgrade, &store).is_err());
        assert_eq!(store.read().unwrap().version, bundled().version + 2);

        // Fresh store reloads cached v9 from disk.
        let reloaded_store = RwLock::new(Arc::new(bundled().clone()));
        let reloaded = load_cached_into(td.path(), &reloaded_store).expect("load cached v9");
        assert_eq!(reloaded.version, bundled().version + 2);
        assert!(reloaded_store.read().unwrap().named("v9-model").is_some());

        // Stale cache older than bundled is ignored on load.
        let stale_store = RwLock::new(Arc::new(bundled().clone()));
        let dir = crate::localfs::judge(td.path()).unwrap();
        let cache_judged = dir.child(CACHE_FILE).unwrap();
        crate::localfs::write(&cache_judged, downgrade).unwrap();
        assert!(load_cached_into(td.path(), &stale_store).is_none());
        assert_eq!(stale_store.read().unwrap().version, bundled().version);

        // Oversized cache file is ignored on load.
        crate::localfs::write(&cache_judged, " ".repeat(MAX_CATALOG_BYTES + 10)).unwrap();
        assert!(load_cached_into(td.path(), &stale_store).is_none());

        // Symlinked cache file is refused on load.
        #[cfg(unix)]
        {
            let target_judged = dir.child("real.json").unwrap();
            crate::localfs::write(&target_judged, &v9).unwrap();
            let cache_unfollowed = dir.unfollowed(CACHE_FILE).unwrap();
            let _ = crate::localfs::remove_unfollowed(&cache_unfollowed);
            std::os::unix::fs::symlink(target_judged.path(), cache_unfollowed.path()).unwrap();
            assert!(load_cached_into(td.path(), &stale_store).is_none());
        }
    }

    #[test]
    fn wire_strings_round_trip() {
        for e in [Effort::None, Effort::Minimal, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh] {
            assert_eq!(effort_case(e.as_str()), Some(e));
        }
        for t in [ServiceTier::Auto, ServiceTier::Default, ServiceTier::Flex, ServiceTier::Priority] {
            assert_eq!(tier_case(t.as_str()), Some(t));
        }
        assert_eq!((Effort::Xhigh.as_str(), ServiceTier::Priority.as_str()), ("xhigh", "priority"));
    }
}
