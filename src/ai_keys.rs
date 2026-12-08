//! AI API keys, one per vendor, kept in Windows Credential Manager under `TermurionAI/<provider>`
//! (ruling 3), a prefix the password manager neither enumerates nor parses. Ports iTerm2's key
//! cache (`AITermControllerObjC.swift:100-339`): a vendor's key is read once and cached for the
//! session, a hard read error is not cached, a key is trimmed before it is stored, an empty key
//! deletes, and the cache is updated before the store is written. Termurion never had iTerm2's
//! shared legacy account, so there is no adoption step. Pure but for `CredStore`; every test
//! uses a fake store and fake keys.

use crate::ai_catalog::Model;
use crate::ai_policy::{self, KeyChoice};
use crate::ai_settings::Vendor;
use crate::pwm::Secret;
use std::collections::HashMap;
use crate::lock_check::{CheckedGuard, CheckedMutex};
use std::sync::OnceLock;

/// The Credential Manager target prefix of every AI key.
pub const TARGET_PREFIX: &str = "TermurionAI/";
/// The comment written on every AI key credential (shown in Control Panel).
pub const COMMENT: &str = "Termurion AI API key";

/// The credential's target: `TermurionAI/` and the provider name.
pub fn target(v: Vendor) -> String {
    format!("{TARGET_PREFIX}{}", v.provider_name())
}

/// The credential's user name, iTerm2's keychain account with "Termurion" for "iTerm2"
/// (`KC:299-318`; Llama keeps iTerm2's "Llama").
pub fn account(v: Vendor) -> String {
    let name = match v {
        Vendor::Llama => "Llama",
        // The account is "xAI", the company, where the title is the product's "Grok".
        Vendor::XAI => "xAI",
        _ => v.provider_name(),
    };
    format!("{name} API Key for Termurion")
}

/// The key as stored: trimmed of whitespace and line ends, None when nothing is left
/// (iTerm2's `keyIsEmpty` and `setAPIKeyOnQueue`).
pub fn normalized(key: &str) -> Option<&str> {
    let t = key.trim();
    (!t.is_empty()).then_some(t)
}

/// The prefixes of the vendors whose keys carry a recognizable one.
const BRANDED_PREFIXES: [&str; 3] = ["sk-ant-", "AIza", "xai-"];

/// Whether a key looks like the vendor's (`KC:322-339`). OpenAI and DeepSeek have no prefix of
/// their own, so any key that is not visibly another vendor's passes: an `xai-` key is never
/// taken for an OpenAI or DeepSeek key.
pub fn key_matches(key: &str, v: Vendor) -> bool {
    let t = key.trim();
    match v {
        Vendor::Anthropic => t.starts_with("sk-ant-"),
        Vendor::Gemini => t.starts_with("AIza"),
        Vendor::XAI => t.starts_with("xai-"),
        Vendor::OpenAI | Vendor::DeepSeek => !BRANDED_PREFIXES.iter().any(|p| t.starts_with(p)),
        Vendor::Llama | Vendor::Apple => true,
    }
}

/// Whether `url` is the vendor's own API host, the only place Automatic sends that vendor's key:
/// the exact host or a name under it (`us.api.x.ai`), never a look-alike that only contains it
/// (`api.x.ai.evil.example`, `evilapi.x.ai`), and only over https. False for a vendor whose key is
/// bound to no host (Ollama's, Apple's).
pub fn own_host(vendor: Vendor, url: &str) -> bool {
    ai_policy::own_host_binding(vendor, url) == Some(true)
}

/// The key choice of a model's requests: its manual choice, and the vendor Automatic asks.
pub fn choice_of(m: &Model) -> KeyChoice {
    KeyChoice { key: m.credential, vendor: m.vendor }
}

/// The vendor whose stored key authorizes `m`, which is also the one to prompt for.
pub fn key_vendor(m: &Model) -> Vendor {
    choice_of(m).key_vendor()
}

/// The credential target of a key stored for one manual model, under its configuration id.
/// None for an id that is not a plain id (a hand-edited settings file), which has no key.
pub fn model_target(id: &str) -> Option<String> {
    let plain = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| format!("{TARGET_PREFIX}Model/{id}"))
}

/// The credential user name of a model's own key.
pub fn model_account(id: &str) -> String {
    format!("AI Model {id} API Key for Termurion")
}

/// Whether a key is known to be stored, known to be absent, or not yet known because nothing has
/// read the store for it this session (`iTermAIKeyPresence`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Unknown,
    Absent,
    Present,
}

fn presence_of(cached: Option<&Option<Secret>>) -> Presence {
    match cached {
        None => Presence::Unknown,
        Some(None) => Presence::Absent,
        Some(Some(_)) => Presence::Present,
    }
}

/// Where keys live. `read` answers `Ok(None)` for a key that is not stored and `Err` only for a
/// genuine failure; `delete` of a key that is not stored succeeds. No error text ever holds a key.
pub trait KeyStore {
    fn read(&mut self, target: &str) -> Result<Option<Secret>, String>;
    fn write(&mut self, target: &str, user: &str, key: &Secret) -> Result<(), String>;
    fn delete(&mut self, target: &str) -> Result<(), String>;
}

/// The session's key cache, keyed by the vendor's raw value. A vendor with no entry has not
/// been read yet (or its last read failed); `Some(None)` is a known absence.
#[derive(Default)]
pub struct Keys {
    cache: HashMap<i64, Option<Secret>>,
    /// Keys stored for one manual model, by configuration id, cached the same way.
    models: HashMap<String, Option<Secret>>,
}

impl Keys {
    /// The vendor's key, read from the store on first use and cached; None when there is no
    /// key or the read failed (a failure is retried on the next call). Code that can tell the
    /// person why uses `get_checked`. Private on purpose: a raw read is not a request's key, so
    /// nothing outside this module can make one (a request goes through `for_model`).
    fn get(&mut self, v: Vendor, store: &mut dyn KeyStore) -> Option<Secret> {
        self.get_checked(v, store).ok().flatten()
    }

    /// As `get`, but a failed read is the Err (for example the Unsupported text on a system with
    /// no credential store), not "no key", so a caller can show it.
    fn get_checked(&mut self, v: Vendor, store: &mut dyn KeyStore) -> Result<Option<Secret>, String> {
        if let Some(cached) = self.cache.get(&v.raw()) {
            return Ok(cached.as_ref().map(Secret::duplicate));
        }
        // A hard error is not cached: the next call retries (`KC:197-203`). A stored key that
        // is only whitespace is no key (`keyIsEmpty`), and that absence is cached.
        let stored = store.read(&target(v))?.filter(|k| normalized(k.expose()).is_some());
        let out = stored.as_ref().map(Secret::duplicate);
        self.cache.insert(v.raw(), stored);
        Ok(out)
    }

    /// Whether the vendor has a key (through the same cache as `get`).
    pub fn is_set(&mut self, v: Vendor, store: &mut dyn KeyStore) -> bool {
        self.get(v, store).is_some()
    }

    /// What the cache knows of the vendor's key, and never more: it takes no store, so it cannot
    /// read one. Settings asks this each time it draws, where a read of the credential store
    /// would prompt (a denied read is not cached) every frame; the answer stays `Unknown` until a
    /// chat, a Test Connection or the Manage AI API Keys dialog reads the key.
    pub fn presence(&self, v: Vendor) -> Presence {
        presence_of(self.cache.get(&v.raw()))
    }

    /// As `presence`, for a manual model's own key.
    pub fn model_presence(&self, id: &str) -> Presence {
        presence_of(self.models.get(id))
    }

    /// The key stored for one manual model, read once and cached like a vendor's.
    fn model_get(&mut self, id: &str, store: &mut dyn KeyStore) -> Option<Secret> {
        if let Some(cached) = self.models.get(id) {
            return cached.as_ref().map(Secret::duplicate);
        }
        let target = model_target(id)?;
        let stored = store.read(&target).ok()?.filter(|k| normalized(k.expose()).is_some());
        let out = stored.as_ref().map(Secret::duplicate);
        self.models.insert(id.to_string(), stored);
        out
    }

    /// Stores a manual model's key, or deletes it when only whitespace is left or `key` is None
    /// (a deleted model's key goes the same way). The cache takes the value first.
    pub fn model_set(&mut self, id: &str, key: Option<&Secret>, store: &mut dyn KeyStore) -> Result<(), String> {
        let Some(target) = model_target(id) else { return Err("This model's id cannot name a stored key.".to_string()) };
        let value = key.and_then(|k| normalized(k.expose())).map(|k| Secret::new(k.to_string()));
        match &value {
            Some(k) => {
                self.models.insert(id.to_string(), Some(k.duplicate()));
                store.write(&target, &model_account(id), k)
            }
            None => {
                self.models.insert(id.to_string(), None);
                store.delete(&target)
            }
        }
    }

    /// The key a request for `m` carries, from the cache or the store: a manual model's own key,
    /// else its key vendor's. It never prompts; the caller asks when this is None.
    pub fn for_model(&mut self, m: &Model, store: &mut dyn KeyStore) -> Option<Secret> {
        // The policy decides first: the store is read only when a key will be sent. Where none
        // is, only the App Review key, if the cache holds it, is returned (it short-circuits a
        // request whatever its host); no other key is ever handed to a request that sends none.
        match ai_policy::key_policy(&m.url, m.api, choice_of(m)) {
            ai_policy::KeyPolicy::ModelKey => m.config_id.as_deref().and_then(|id| self.model_get(id, store)),
            ai_policy::KeyPolicy::VendorKey => self.get(key_vendor(m), store),
            _ => self.cache.get(&key_vendor(m).raw()).and_then(|k| k.as_ref()).filter(|k| k.expose() == crate::ai_turn::REVIEW_KEY).map(Secret::duplicate),
        }
    }

    /// Stores the trimmed key, or deletes it when only whitespace is left. The cache takes the
    /// new value first, so a failed write still answers the new key for the session
    /// (`KC:257-265`); the store's error is returned.
    pub fn set(&mut self, v: Vendor, key: &Secret, store: &mut dyn KeyStore) -> Result<(), String> {
        let value = normalized(key.expose()).map(|k| Secret::new(k.to_string()));
        let t = target(v);
        match &value {
            Some(k) => {
                self.cache.insert(v.raw(), Some(k.duplicate()));
                store.write(&t, &account(v), k)
            }
            None => {
                self.cache.insert(v.raw(), None);
                store.delete(&t)
            }
        }
    }
}

/// The app's one key cache (12b's providers and the settings window share it). Its public
/// methods answer presence or take the store as an argument; the raw reads are private.
pub fn shared() -> &'static CheckedMutex<Keys> {
    // Held while the system's store is asked, so it is checked: `lock_order::AI_KEYS`.
    static SHARED: OnceLock<CheckedMutex<Keys>> = OnceLock::new();
    SHARED.get_or_init(|| CheckedMutex::new(crate::lock_order::AI_KEYS, Keys::default()))
}

/// The key a request for `m` carries, through the app's one cache and the system store.
pub fn stored_for(m: &Model) -> Option<Secret> {
    cache().for_model(m, &mut *system_store())
}

/// Whether the vendor has a key. It answers yes or no and hands out nothing.
pub fn is_set(v: Vendor) -> bool {
    cache().is_set(v, &mut *system_store())
}

/// Why the system's key store cannot be read for `v`, when it cannot (the Unsupported text where
/// there is no credential store); None when the read works or the key is cached. For the prompt
/// that asks for a key, so the person is told instead of seeing only a blank "no key".
pub fn read_problem(v: Vendor) -> Option<String> {
    cache().get_checked(v, &mut *system_store()).err()
}

/// A vendor's key for the Manage AI API Keys dialog's field, which shows it back to the person
/// who typed it. Never a request's key. It asks for the settings window's `DialogSeat`, which
/// only `settings_ai` can make, so no other code can read a raw key this way.
pub fn dialog_key(_seat: &crate::settings_ai::DialogSeat, v: Vendor) -> Option<Secret> {
    cache().get(v, &mut *system_store())
}

/// A manual model's own key for its editor's field, read only when the person opens the editor
/// on a model that uses one. Never a request's key. Same `DialogSeat` as `dialog_key`.
pub fn own_key(_seat: &crate::settings_ai::DialogSeat, id: &str) -> Option<Secret> {
    cache().model_get(id, &mut *system_store())
}

/// Stores the key the person typed for a vendor (an empty one deletes it).
pub fn save_vendor(v: Vendor, key: &Secret) -> Result<(), String> {
    cache().set(v, key, &mut *system_store())
}

/// Stores a manual model's own key, or deletes it when `key` is None.
pub fn save_own_key(id: &str, key: Option<&Secret>) -> Result<(), String> {
    cache().model_set(id, key, &mut *system_store())
}

fn cache() -> CheckedGuard<'static, Keys> {
    shared().lock().unwrap_or_else(|e| e.into_inner())
}

/// Proof that the caller is this module. Only `ai_keys` can make one (the field is private), and
/// the credential store's generic calls ask for it, so no other code can read, write or delete a
/// vendor's key there: it would not compile.
pub struct StorePass(());

fn pass() -> StorePass {
    StorePass(())
}

/// The system's key store: Credential Manager on Windows, the Keychain on macOS, the Secret Service on Linux.
fn system_store() -> Box<dyn KeyStore> {
    Box::new(CredStore)
}

/// The platform credential store, through `platform::credentials` (which refuses any target that is
/// not Termurion's).
struct CredStore;

impl KeyStore for CredStore {
    fn read(&mut self, target: &str) -> Result<Option<Secret>, String> {
        crate::platform::credentials::read(&pass(), target, "API key")
    }

    fn write(&mut self, target: &str, user: &str, key: &Secret) -> Result<(), String> {
        crate::platform::credentials::write(&pass(), target, user, key, COMMENT, "API key")
    }

    /// Clearing a key that is already gone is fine, so the bool is dropped.
    fn delete(&mut self, target: &str) -> Result<(), String> {
        crate::platform::credentials::delete(&pass(), target).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_settings::ManualKey;
    use crate::pwm_source;
    use std::collections::VecDeque;

    /// The cache is held while the system's store is asked; a store that read the cache again
    /// panics with the lock's name in tests instead of hanging. A cache of its own, so the app's
    /// shared one is never poisoned.
    #[test]
    #[should_panic(expected = "the lock ai_keys cache is taken twice on one thread")]
    fn the_key_cache_lock_is_checked() {
        struct ReadsTheCache<'a>(&'a CheckedMutex<Keys>);
        impl KeyStore for ReadsTheCache<'_> {
            fn read(&mut self, _: &str) -> Result<Option<Secret>, String> {
                drop(self.0.lock());
                Ok(None)
            }
            fn write(&mut self, _: &str, _: &str, _: &Secret) -> Result<(), String> {
                Ok(())
            }
            fn delete(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }
        let keys = CheckedMutex::new(crate::lock_order::AI_KEYS, Keys::default());
        let mut store = ReadsTheCache(&keys);
        keys.lock().unwrap().is_set(Vendor::OpenAI, &mut store);
    }

    /// A map of target to key, a log of (op, target, user) that never holds key text, and
    /// scripted answers that win over the map.
    #[derive(Default)]
    struct FakeStore {
        map: HashMap<String, Secret>,
        log: Vec<(&'static str, String, String)>,
        read_answers: VecDeque<Result<Option<Secret>, String>>,
        write_error: Option<String>,
    }

    impl KeyStore for FakeStore {
        fn read(&mut self, target: &str) -> Result<Option<Secret>, String> {
            self.log.push(("read", target.to_string(), String::new()));
            if let Some(a) = self.read_answers.pop_front() {
                return a;
            }
            Ok(self.map.get(target).map(Secret::duplicate))
        }

        fn write(&mut self, target: &str, user: &str, key: &Secret) -> Result<(), String> {
            self.log.push(("write", target.to_string(), user.to_string()));
            if let Some(e) = &self.write_error {
                return Err(e.clone());
            }
            self.map.insert(target.to_string(), key.duplicate());
            Ok(())
        }

        fn delete(&mut self, target: &str) -> Result<(), String> {
            self.log.push(("delete", target.to_string(), String::new()));
            self.map.remove(target);
            Ok(())
        }
    }

    fn reads(s: &FakeStore) -> usize {
        s.log.iter().filter(|(op, _, _)| *op == "read").count()
    }

    /// The key text compared without ever printing it.
    fn is(k: &Option<Secret>, want: &str) -> bool {
        k.as_ref().is_some_and(|s| s.expose() == want)
    }

    /// A store whose every call fails, as the Unix stand-in does.
    struct UnsupportedStore;

    impl KeyStore for UnsupportedStore {
        fn read(&mut self, _t: &str) -> Result<Option<Secret>, String> {
            Err(crate::platform::Unsupported { feature: "Password manager", plural: false }.to_string())
        }
        fn write(&mut self, _t: &str, _u: &str, _k: &Secret) -> Result<(), String> {
            Err(crate::platform::Unsupported { feature: "Password manager", plural: false }.to_string())
        }
        fn delete(&mut self, _t: &str) -> Result<(), String> {
            Err(crate::platform::Unsupported { feature: "Password manager", plural: false }.to_string())
        }
    }

    /// A read that fails is the error, not "no key"; `get` still answers None and does not cache it.
    #[test]
    fn ai_key_read_surfaces_unsupported() {
        let mut keys = Keys::default();
        let e = keys.get_checked(Vendor::OpenAI, &mut UnsupportedStore).unwrap_err();
        assert!(e.contains("Password manager is not available"), "{e}");
        assert!(keys.get(Vendor::OpenAI, &mut UnsupportedStore).is_none());
        assert!(keys.get_checked(Vendor::OpenAI, &mut UnsupportedStore).is_err());
    }

    #[test]
    fn key_targets_stay_out_of_the_password_manager() {
        let want = [
            (Vendor::OpenAI, "TermurionAI/OpenAI"),
            (Vendor::Anthropic, "TermurionAI/Anthropic"),
            (Vendor::Gemini, "TermurionAI/Gemini"),
            (Vendor::DeepSeek, "TermurionAI/DeepSeek"),
            (Vendor::Llama, "TermurionAI/Ollama"),
            (Vendor::Apple, "TermurionAI/Apple Intelligence"),
            (Vendor::XAI, "TermurionAI/Grok"),
        ];
        for (v, t) in want {
            let got = target(v);
            assert_eq!(got, t);
            assert!(got.starts_with(TARGET_PREFIX));
            assert!(pwm_source::parse_target(&got).is_none(), "{got}");
            assert!(!got.starts_with(&format!("{}/", pwm_source::SERVICE)), "{got}");
        }
        assert_eq!(account(Vendor::OpenAI), "OpenAI API Key for Termurion");
        assert_eq!(account(Vendor::Anthropic), "Anthropic API Key for Termurion");
        assert_eq!(account(Vendor::Gemini), "Gemini API Key for Termurion");
        assert_eq!(account(Vendor::DeepSeek), "DeepSeek API Key for Termurion");
        assert_eq!(account(Vendor::Llama), "Llama API Key for Termurion");
        assert_eq!(account(Vendor::Apple), "Apple Intelligence API Key for Termurion");
        assert_eq!(account(Vendor::XAI), "xAI API Key for Termurion");
        assert!(!format!("{:?}", Secret::new("sk-ant-1".into())).contains("sk-ant-1"));
        assert_eq!(COMMENT, "Termurion AI API key");
    }

    #[test]
    fn keys_follow_iterm2() {
        let mut s = FakeStore::default();
        let mut k = Keys::default();
        assert!(k.set(Vendor::Anthropic, &Secret::new("  sk-ant-1 \n".into()), &mut s).is_ok());
        assert_eq!(s.log, vec![("write", "TermurionAI/Anthropic".to_string(), "Anthropic API Key for Termurion".to_string())]);
        assert!(is(&s.map.get("TermurionAI/Anthropic").map(Secret::duplicate), "sk-ant-1"));
        assert!(is(&k.get(Vendor::Anthropic, &mut s), "sk-ant-1"));
        assert_eq!(reads(&s), 0);

        s.log.clear();
        assert!(k.set(Vendor::Anthropic, &Secret::new("   ".into()), &mut s).is_ok());
        assert_eq!(s.log, vec![("delete", "TermurionAI/Anthropic".to_string(), String::new())]);
        assert!(!s.map.contains_key("TermurionAI/Anthropic"));
        assert!(!k.is_set(Vendor::Anthropic, &mut s));
        assert!(k.get(Vendor::Anthropic, &mut s).is_none());
        assert_eq!(reads(&s), 0);

        // One write: iTerm2's second (legacy account) write names the same item.
        s.log.clear();
        assert!(k.set(Vendor::OpenAI, &Secret::new("k".into()), &mut s).is_ok());
        assert_eq!(s.log, vec![("write", "TermurionAI/OpenAI".to_string(), "OpenAI API Key for Termurion".to_string())]);

        // A fresh cache reads once.
        let mut s = FakeStore::default();
        s.map.insert("TermurionAI/Gemini".into(), Secret::new("g".into()));
        let mut k = Keys::default();
        assert!(is(&k.get(Vendor::Gemini, &mut s), "g"));
        assert!(is(&k.get(Vendor::Gemini, &mut s), "g"));
        assert!(k.is_set(Vendor::Gemini, &mut s));
        assert_eq!(s.log, vec![("read", "TermurionAI/Gemini".to_string(), String::new())]);

        // A failed write is returned, and the new key is still cached for the session.
        let mut s = FakeStore { write_error: Some("boom".into()), ..Default::default() };
        let mut k = Keys::default();
        assert_eq!(k.set(Vendor::Anthropic, &Secret::new("sk-ant-2".into()), &mut s), Err("boom".to_string()));
        assert!(is(&k.get(Vendor::Anthropic, &mut s), "sk-ant-2"));
        assert_eq!(reads(&s), 0);

        assert_eq!(normalized("  "), None);
        assert_eq!(normalized(""), None);
        assert_eq!(normalized(" a "), Some("a"));
        assert_eq!(normalized("\ta\r\n"), Some("a"));
    }

    #[test]
    fn hard_errors_are_not_cached() {
        let mut s = FakeStore::default();
        s.read_answers = VecDeque::from([Err("locked".to_string()), Err("locked".to_string()), Ok(Some(Secret::new("d".into())))]);
        let mut k = Keys::default();
        assert!(k.get(Vendor::DeepSeek, &mut s).is_none());
        assert!(k.get(Vendor::DeepSeek, &mut s).is_none());
        assert!(is(&k.get(Vendor::DeepSeek, &mut s), "d"));
        assert_eq!(reads(&s), 3);
        assert!(is(&k.get(Vendor::DeepSeek, &mut s), "d"));
        assert!(k.is_set(Vendor::DeepSeek, &mut s));
        assert_eq!(reads(&s), 3);
        // A key stored as whitespace reads as no key (iTerm2's keyIsEmpty), and that is cached.
        let mut s = FakeStore::default();
        s.map.insert("TermurionAI/OpenAI".into(), Secret::new(" \n".into()));
        let mut k = Keys::default();
        assert!(!k.is_set(Vendor::OpenAI, &mut s));
        assert!(k.get(Vendor::OpenAI, &mut s).is_none());
        assert_eq!(reads(&s), 1);
    }

    #[test]
    fn prefix_checks_follow_iterm2() {
        assert!(key_matches("sk-ant-x", Vendor::Anthropic));
        assert!(!key_matches("sk-x", Vendor::Anthropic));
        assert!(key_matches("AIza1", Vendor::Gemini));
        assert!(!key_matches("sk-1", Vendor::Gemini));
        assert!(!key_matches("sk-ant-x", Vendor::OpenAI));
        assert!(!key_matches("AIza", Vendor::DeepSeek));
        assert!(key_matches(" sk-1 ", Vendor::OpenAI));
        assert!(key_matches("anything", Vendor::Llama));
        assert!(key_matches("anything", Vendor::Apple));
        assert!(key_matches("sk-1", Vendor::DeepSeek));
        // An xai- key is Grok's, and never taken for an OpenAI or DeepSeek key.
        assert!(key_matches(" xai-abc ", Vendor::XAI));
        assert!(!key_matches("sk-1", Vendor::XAI) && !key_matches("AIza1", Vendor::XAI) && !key_matches("sk-ant-x", Vendor::XAI));
        assert!(!key_matches("xai-abc", Vendor::OpenAI) && !key_matches("xai-abc", Vendor::DeepSeek));
        assert!(!key_matches("xai-abc", Vendor::Anthropic) && !key_matches("xai-abc", Vendor::Gemini));
        assert!(key_matches("anything", Vendor::Llama) && key_matches("xai-abc", Vendor::Apple));
    }

    #[test]
    fn own_host_is_the_vendors_exact_host_or_a_name_under_it() {
        let own = [
            (Vendor::OpenAI, "https://api.openai.com/v1/responses"),
            (Vendor::OpenAI, "https://myco.openai.azure.com/openai/deployments/x/chat/completions"),
            (Vendor::OpenAI, "https://x.openai.azure.us/openai/deployments/d/chat/completions"),
            (Vendor::OpenAI, "https://x.cognitiveservices.azure.cn/openai/deployments/d/chat/completions"),
            (Vendor::OpenAI, "https://my-endpoint.eastus2.models.ai.azure.com/v1/chat/completions"),
            (Vendor::Anthropic, "https://api.anthropic.com/v1/messages"),
            (Vendor::Gemini, "https://generativelanguage.googleapis.com/v1beta/models/{{MODEL}}"),
            (Vendor::DeepSeek, "https://api.deepseek.com/chat/completions"),
            (Vendor::XAI, "https://api.x.ai/v1/chat/completions"),
            (Vendor::XAI, "https://us.api.x.ai/v1/chat/completions"),
            (Vendor::XAI, "https://API.X.AI./v1/chat/completions"),
        ];
        for (v, url) in own {
            assert!(own_host(v, url), "{v:?} at {url}");
            for other in Vendor::KEY_ORDER.into_iter().filter(|o| *o != v) {
                assert!(!own_host(other, url), "{other:?} is not at {url}");
            }
        }
        // Look-alikes: the name inside a longer host, behind userinfo, in a path or a fragment.
        for url in [
            "https://api.x.ai.evil.com/v1/chat/completions",
            "https://evilapi.x.ai/v1/chat/completions",
            "https://x.ai/v1",
            "https://api.x.ai@evil.example/v1",
            "https://evil.example/api.x.ai/v1",
            "https://evil.example#@api.x.ai/",
            "https://api.openai.com.evil.example/v1",
            "https://notapi.openai.co/v1",
            "https://evilanthropic.com/v1/messages",
            "https://generativelanguage.googleapis.com.evil.example/v1beta",
            "https://api.deepseek.com.evil.example/chat/completions",
            "https://qagw.eastus.cloudapp.azure.com/v1",
            "https://myco.openai.azure.com.evil.example/v1",
        ] {
            for v in Vendor::KEY_ORDER {
                assert!(!own_host(v, url), "{v:?} at {url}");
            }
        }
        // Plain http, no scheme, and a URL with no host are never a vendor's own.
        for url in ["http://api.x.ai/v1", "api.x.ai/v1", "", "https:///v1", "https://api.x.ai\\@evil.example/"] {
            assert!(!own_host(Vendor::XAI, url), "{url}");
        }
        // Ollama's and Apple's keys are bound to no host.
        assert!(!own_host(Vendor::Llama, "http://localhost:11434/api/chat") && !own_host(Vendor::Apple, ""));
    }

    #[test]
    fn a_models_own_key_is_stored_by_its_id() {
        assert_eq!(model_target("0F3A-77_x").as_deref(), Some("TermurionAI/Model/0F3A-77_x"));
        assert!(pwm_source::parse_target("TermurionAI/Model/ID").is_none(), "out of the password manager");
        let long = "x".repeat(65);
        for bad in ["", "a/b", "a b", "..", "a\\b", long.as_str()] {
            assert_eq!(model_target(bad), None, "{bad:?}");
        }
        assert_eq!(model_account("ID-1"), "AI Model ID-1 API Key for Termurion");

        let mut s = FakeStore::default();
        let mut k = Keys::default();
        assert_eq!(k.model_presence("ID-1"), Presence::Unknown);
        k.model_set("ID-1", Some(&Secret::new("  own-key \n".into())), &mut s).unwrap();
        assert_eq!(s.log, vec![("write", "TermurionAI/Model/ID-1".to_string(), "AI Model ID-1 API Key for Termurion".to_string())]);
        assert!(is(&s.map.get("TermurionAI/Model/ID-1").map(Secret::duplicate), "own-key"), "trimmed");
        assert_eq!(k.model_presence("ID-1"), Presence::Present);
        assert!(is(&k.model_get("ID-1", &mut s), "own-key"));
        assert_eq!(reads(&s), 0, "the cache answers");
        // The vendor keys are a different cache: no vendor's key is a model's.
        assert_eq!(k.presence(Vendor::OpenAI), Presence::Unknown);

        // A fresh cache reads once; a key stored for another model is not this one's.
        let mut k = Keys::default();
        assert!(is(&k.model_get("ID-1", &mut s), "own-key"));
        assert!(k.model_get("ID-1", &mut s).is_some());
        assert_eq!(reads(&s), 1);
        assert!(k.model_get("ID-2", &mut s).is_none());
        assert_eq!(k.model_presence("ID-2"), Presence::Absent);

        // Deleting, whitespace and None remove the key.
        k.model_set("ID-1", Some(&Secret::new("   ".into())), &mut s).unwrap();
        assert!(!s.map.contains_key("TermurionAI/Model/ID-1"));
        assert_eq!(k.model_presence("ID-1"), Presence::Absent);
        assert!(k.model_get("ID-1", &mut s).is_none());
        k.model_set("ID-1", Some(&Secret::new("again".into())), &mut s).unwrap();
        k.model_set("ID-1", None, &mut s).unwrap();
        assert!(!s.map.contains_key("TermurionAI/Model/ID-1"));
        // An id that cannot name a credential has no key, and cannot be stored.
        assert!(k.model_set("a/b", Some(&Secret::new("k".into())), &mut s).is_err());
        assert!(k.model_get("a/b", &mut s).is_none());
        // A failed write still serves the key for the session, as a vendor's does.
        let mut broken = FakeStore { write_error: Some("boom".into()), ..Default::default() };
        let mut k = Keys::default();
        assert_eq!(k.model_set("ID-3", Some(&Secret::new("k3".into())), &mut broken), Err("boom".to_string()));
        assert!(is(&k.model_get("ID-3", &mut broken), "k3"));
    }

    #[test]
    fn a_requests_key_follows_the_models_choice() {
        use crate::ai_model::fixture;
        use crate::ai_settings::Api;
        let mut s = FakeStore::default();
        s.map.insert("TermurionAI/OpenAI".into(), Secret::new("sk-openai".into()));
        s.map.insert("TermurionAI/Grok".into(), Secret::new("xai-key".into()));
        s.map.insert("TermurionAI/Model/ID-9".into(), Secret::new("own".into()));
        let mut k = Keys::default();
        let mut m = fixture("gpt-4o", "https://openrouter.ai/api/v1/chat/completions", Api::ChatCompletions);
        // Automatic at a gateway sends no key, so none is read; the vendor's own host reads it.
        assert!(k.for_model(&m, &mut s).is_none());
        assert_eq!(reads(&s), 0);
        m.url = "https://api.openai.com/v1/chat/completions".into();
        assert!(is(&k.for_model(&m, &mut s), "sk-openai"));
        m.url = "https://openrouter.ai/api/v1/chat/completions".into();
        m.credential = ManualKey::Vendor(Vendor::XAI);
        assert!(is(&k.for_model(&m, &mut s), "xai-key"));
        assert_eq!(key_vendor(&m), Vendor::XAI);
        m.credential = ManualKey::Own;
        assert!(k.for_model(&m, &mut s).is_none(), "no id, no own key");
        m.config_id = Some("ID-9".into());
        assert!(is(&k.for_model(&m, &mut s), "own"));
        assert_eq!(key_vendor(&m), Vendor::OpenAI, "an own key has no vendor to ask for");
        assert_eq!(choice_of(&m), KeyChoice { key: ManualKey::Own, vendor: Vendor::OpenAI });
    }

    /// A key the policy will not send is never read from the store (a read can prompt), yet a key
    /// already in the cache still answers, for the App Review key.
    #[test]
    fn the_store_is_read_only_when_a_key_will_be_sent() {
        use crate::ai_model::fixture;
        use crate::ai_settings::Api;
        let mut s = FakeStore::default();
        s.map.insert("TermurionAI/OpenAI".into(), Secret::new("sk-openai".into()));
        let mut k = Keys::default();
        for (url, key) in [
            ("http://localhost:1234/v1/chat/completions", ManualKey::Automatic),
            ("https://openrouter.ai/api/v1/chat/completions", ManualKey::Automatic),
            ("https://api.openai.com/v1/chat/completions", ManualKey::None),
        ] {
            let mut m = fixture("gpt-4o", url, Api::ChatCompletions);
            m.credential = key;
            assert!(k.for_model(&m, &mut s).is_none(), "{url} {key:?}");
        }
        assert_eq!(reads(&s), 0, "no key goes there, so no read");
        let mut own_host = fixture("gpt-4o", "https://api.openai.com/v1/chat/completions", Api::ChatCompletions);
        assert!(is(&k.for_model(&own_host, &mut s), "sk-openai"));
        assert_eq!(reads(&s), 1);
        // Cached now, but a model that sends no key is not handed it: only the review key passes.
        own_host.url = "http://localhost:1234/v1/chat/completions".into();
        assert!(k.for_model(&own_host, &mut s).is_none());
        own_host.credential = ManualKey::None;
        own_host.url = "https://api.openai.com/v1/chat/completions".into();
        assert!(k.for_model(&own_host, &mut s).is_none(), "a model set to send no key never gets the cached OpenAI key");
        let mut review = Keys::default();
        review.set(Vendor::OpenAI, &Secret::new(crate::ai_turn::REVIEW_KEY.into()), &mut s).unwrap();
        own_host.url = "http://localhost:1234/v1/chat/completions".into();
        assert!(is(&review.for_model(&own_host, &mut s), crate::ai_turn::REVIEW_KEY));
        assert_eq!(reads(&s), 1);
        let mut own = fixture("m", "https://gw.example/v1", Api::ChatCompletions);
        own.credential = ManualKey::Own;
        own.config_id = Some("ID-5".into());
        assert!(k.for_model(&own, &mut s).is_none());
        assert_eq!(reads(&s), 2, "its own key is read: one will be sent");
    }

    /// The chat title is sent to the chat's model, so it carries that model's key: a gateway model on
    /// its own key or on another vendor's key never gets the OpenAI key (F-092).
    #[test]
    fn the_title_request_reads_the_models_own_key() {
        use crate::ai_model::fixture;
        use crate::ai_settings::Api;
        let mut s = FakeStore::default();
        s.map.insert("TermurionAI/OpenAI".into(), Secret::new("sk-openai".into()));
        s.map.insert("TermurionAI/Grok".into(), Secret::new("xai-key".into()));
        s.map.insert("TermurionAI/Model/GW".into(), Secret::new("gateway-own".into()));
        let mut k = Keys::default();
        let mut gw = fixture("gpt-4o", "https://openrouter.ai/api/v1/chat/completions", Api::ChatCompletions);
        gw.config_id = Some("GW".into());
        gw.credential = ManualKey::Own;
        assert!(is(&k.for_model(&gw, &mut s), "gateway-own"), "its own key, not the OpenAI key its name suggests");
        gw.credential = ManualKey::Vendor(Vendor::XAI);
        assert!(is(&k.for_model(&gw, &mut s), "xai-key"));
        gw.credential = ManualKey::Automatic;
        assert!(k.for_model(&gw, &mut s).is_none(), "Automatic sends the OpenAI key nowhere but OpenAI's host");
        gw.credential = ManualKey::None;
        assert!(k.for_model(&gw, &mut s).is_none());
        // The title request itself (a turn on that model) carries only the key the policy gave it.
        let own = {
            let mut m = gw.clone();
            m.credential = ManualKey::Own;
            m
        };
        let key = k.for_model(&own, &mut s);
        assert_eq!(crate::ai_turn::registration(&own, key.as_ref()), Some(crate::ai_turn::Key::Use("gateway-own")));
    }

    /// The class is closed by types, not by this test: `Keys::get`, `get_checked` and `model_get` are
    /// private, `system_store` and `CredStore` are private, and the credential store's generic calls
    /// ask for a `StorePass` only this module can make, so a raw key read outside `ai_keys` does not
    /// compile. This text check is a second net for what the types cannot say: outside this file,
    /// nothing names the store, and only the settings window locks the shared cache (for the
    /// presence its hints show).
    #[test]
    fn no_request_reads_a_vendor_key_directly() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![src.clone()];
        let mut wrong = Vec::new();
        let mut seen = 0;
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                    continue;
                }
                if p.extension().is_none_or(|x| x != "rs") {
                    continue;
                }
                seen += 1;
                let rel = p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                if rel == "ai_keys.rs" {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                let live = text.split("#[cfg(test)]").next().unwrap_or("");
                let code = |l: &&str| !l.trim_start().starts_with("//");
                let store = live.lines().filter(code).filter(|l| l.contains("system_store") || l.contains("CredStore") || l.contains("credentials::read(")).count();
                let cache = live.lines().filter(code).filter(|l| l.contains("keys::shared()")).count();
                let cache_ok = if rel == "settings_ai.rs" { 1 } else { 0 };
                if store > 0 {
                    wrong.push(format!("{rel}: {store} lines name the key store"));
                }
                if cache != cache_ok {
                    wrong.push(format!("{rel}: {cache} lines lock the shared key cache, {cache_ok} allowed"));
                }
            }
        }
        assert!(seen > 400, "every source file is read ({seen})");
        assert!(wrong.is_empty(), "read a request's key through ai_keys::stored_for(&model):\n{}", wrong.join("\n"));
    }

    /// `dialog_key` and `own_key` hand out a raw key, so they ask for the settings window's
    /// `DialogSeat`, a type only `settings_ai` can make (its field is private). The text check
    /// is the second net: nothing else calls them or names the seat's constructor.
    #[test]
    fn raw_dialog_key_reads_are_the_settings_windows_alone() {
        let src = include_str!("ai_keys.rs");
        let prod = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(prod.contains("pub fn dialog_key(_seat: &crate::settings_ai::DialogSeat,") && prod.contains("pub fn own_key(_seat: &crate::settings_ai::DialogSeat,"));
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![root.clone()];
        let mut wrong = Vec::new();
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                    continue;
                }
                let rel = p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
                if p.extension().is_none_or(|x| x != "rs") || rel == "ai_keys.rs" || rel == "settings_ai.rs" {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                let live = text.split("#[cfg(test)]").next().unwrap_or("");
                let hits = live.lines().filter(|l| !l.trim_start().starts_with("//")).filter(|l| l.contains("ai_keys::dialog_key(") || l.contains("ai_keys::own_key(") || l.contains("DialogSeat")).count();
                if hits > 0 {
                    wrong.push(format!("{rel}: {hits} lines"));
                }
            }
        }
        assert!(wrong.is_empty(), "only settings_ai reads a raw key for a field:\n{}", wrong.join("\n"));
        let ui = include_str!("settings_ai.rs");
        assert!(ui.contains("pub struct DialogSeat(());"), "the seat's field is private to the settings window");
    }

    /// A failed read of a model's own key is no key, and is not remembered as one.
    #[test]
    fn a_failed_own_key_read_is_not_cached() {
        struct Fails;
        impl KeyStore for Fails {
            fn read(&mut self, _: &str) -> Result<Option<Secret>, String> {
                Err("denied".into())
            }
            fn write(&mut self, _: &str, _: &str, _: &Secret) -> Result<(), String> {
                Ok(())
            }
            fn delete(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }
        let mut k = Keys::default();
        assert!(k.model_get("ID-OWN", &mut Fails).is_none());
        assert_eq!(k.model_presence("ID-OWN"), Presence::Unknown);
    }
}
