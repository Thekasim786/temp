//! Providers the CLI knows, where their keys come from, and the endpoint built from
//! them. A preset's key is filed under the preset and only ever sent to the preset's
//! own URL; a custom endpoint's key is filed under its host and port.

use agent_providers::models::{self, ModelInfo, ModelPage, Price, Rates};
use agent_providers::{ApiKey, Endpoint, ProviderKind};
use secrets::Secret;

use crate::args::{Limits, Target};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Anthropic,
    OpenRouter,
    DeepSeek,
    Ollama,
    /// Any OpenAI-compatible endpoint, given with `--base-url`.
    Custom,
}

impl Provider {
    pub const NAMES: &'static str = "anthropic, openrouter, deepseek, ollama or custom";

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "anthropic" => Provider::Anthropic,
            "openrouter" => Provider::OpenRouter,
            "deepseek" => Provider::DeepSeek,
            "ollama" => Provider::Ollama,
            "custom" => Provider::Custom,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenRouter => "openrouter",
            Provider::DeepSeek => "deepseek",
            Provider::Ollama => "ollama",
            Provider::Custom => "custom",
        }
    }

    fn kind(self) -> ProviderKind {
        match self {
            Provider::Anthropic => ProviderKind::Anthropic,
            _ => ProviderKind::OpenAiCompatible,
        }
    }

    /// The preset URL; `None` for a custom provider.
    fn base_url(self) -> Option<&'static str> {
        match self {
            Provider::Anthropic => Some("https://api.anthropic.com"),
            Provider::OpenRouter => Some("https://openrouter.ai/api/v1"),
            Provider::DeepSeek => Some("https://api.deepseek.com"),
            Provider::Ollama => Some("http://localhost:11434/v1"),
            Provider::Custom => None,
        }
    }

    /// The environment variable a key may come from; `None` when no key is used.
    pub fn env_var(self) -> Option<&'static str> {
        match self {
            Provider::Anthropic => Some("ANTHROPIC_API_KEY"),
            Provider::OpenRouter => Some("OPENROUTER_API_KEY"),
            Provider::DeepSeek => Some("DEEPSEEK_API_KEY"),
            Provider::Ollama => None,
            Provider::Custom => Some("KNURL_API_KEY"),
        }
    }

    /// Whether requests fail without a key. A custom endpoint may not need one (a
    /// local server).
    fn needs_key(self) -> bool {
        !matches!(self, Provider::Ollama | Provider::Custom)
    }
}

impl Target {
    pub fn url(&self) -> &str {
        self.provider
            .base_url()
            .or(self.base_url.as_deref())
            .unwrap_or_default()
    }

    /// The credential-store account for this endpoint's key, or why there is none.
    pub fn account(&self) -> Result<String, String> {
        match self.provider {
            Provider::Ollama => Err("Ollama runs on this computer and needs no key.".into()),
            Provider::Custom => {
                let url = url::Url::parse(self.url())
                    .map_err(|e| format!("The base URL is not valid: {e}."))?;
                let host = url
                    .host_str()
                    .ok_or("The base URL has no host.")?
                    .to_ascii_lowercase();
                Ok(match url.port() {
                    Some(port) => format!("endpoint:{host}:{port}"),
                    None => format!("endpoint:{host}"),
                })
            }
            preset => Ok(format!("provider:{}", preset.name())),
        }
    }

    /// The endpoint, with the key found for it.
    pub fn endpoint(&self, key: Option<ApiKey>) -> Result<Endpoint, String> {
        Endpoint::new(self.provider.kind(), self.url(), key).map_err(|e| e.message)
    }
}

/// What is known about `model`: the user's limits, then the built-in table, then the
/// provider's own page about it (a short request, only when the table does not know
/// it). The second value says what is not known, for the user.
pub fn model_info(
    provider: Provider,
    endpoint: &Endpoint,
    model: &str,
    limits: &Limits,
) -> (ModelInfo, Option<String>) {
    let mut info = ModelInfo {
        context_window: limits.context_window,
        ..ModelInfo::default()
    }
    .or(match provider {
        Provider::Anthropic => models::anthropic_model(model),
        Provider::DeepSeek => models::deepseek_model(model),
        // Free on this computer; its cloud models are not.
        Provider::Ollama if !model.ends_with("cloud") => ModelInfo {
            price: Some(Price::Flat(Rates::default())),
            ..ModelInfo::default()
        },
        _ => ModelInfo::default(),
    });
    let page = match provider {
        Provider::Anthropic => Some(ModelPage::Anthropic),
        Provider::OpenRouter => Some(ModelPage::OpenRouter),
        _ => None,
    };
    if let Some(page) = page.filter(|_| !info.has_limits())
        && let Ok(found) = models::lookup(endpoint, page, model)
    {
        info = info.or(found);
    }
    let note = info.context_window.is_none().then(|| {
        format!(
            "The context window of {model} is not known; {} tokens are assumed. Set it with --context-window (in the editor: agent.knurl.contextWindow).",
            info.window()
        )
    });
    (info, note)
}

/// Refuses a cost limit that could never be kept, before anything is sent.
pub fn check_cost_limit(
    provider: Provider,
    info: &ModelInfo,
    limits: &Limits,
) -> Result<(), String> {
    // OpenRouter says what each request cost.
    let known = info.price.is_some() || provider == Provider::OpenRouter;
    if limits.max_cost.is_some() && !known {
        return Err(
            "A cost limit needs a model whose price is known, and this one's is not.".into(),
        );
    }
    Ok(())
}

/// Where a key was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Environment(&'static str),
    CredentialStore,
}

/// Finds the key for `target`: its environment variable first (an explicit choice
/// for this run), then the credential store. `env` and `store` are the lookups,
/// passed in so tests use their own; `store` is only called when needed.
pub fn find_key(
    target: &Target,
    env: impl Fn(&str) -> Option<String>,
    store: impl FnOnce(&str) -> Result<Option<Secret>, secrets::Error>,
) -> Result<Option<(ApiKey, KeySource)>, String> {
    let provider = target.provider;
    let Some(var) = provider.env_var() else {
        return Ok(None);
    };
    if let Some(value) = env(var).filter(|v| !v.trim().is_empty()) {
        let key = ApiKey::new(&value).map_err(|e| format!("{var}: {}", e.message))?;
        return Ok(Some((key, KeySource::Environment(var))));
    }
    let missing = || {
        format!(
            "No API key for {name}. Save one with `knurl-agent key set --provider {name}`, or set {var}.",
            name = provider.name()
        )
    };
    let found = target.account().and_then(|account| {
        store(&account)
            .map_err(|e| format!("The key could not be read: {e}. You can set {var} instead."))
    });
    match found {
        Ok(Some(secret)) => {
            let key = ApiKey::new(secret.expose()).map_err(|e| e.message)?;
            Ok(Some((key, KeySource::CredentialStore)))
        }
        Ok(None) if provider.needs_key() => Err(missing()),
        Ok(None) => Ok(None),
        Err(e) if provider.needs_key() => Err(e),
        // A custom endpoint may need no key; it says so itself if it does.
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(provider: Provider, base_url: Option<&str>) -> Target {
        Target {
            provider,
            base_url: base_url.map(str::to_owned),
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn names_round_trip() {
        for provider in [
            Provider::Anthropic,
            Provider::OpenRouter,
            Provider::DeepSeek,
            Provider::Ollama,
            Provider::Custom,
        ] {
            assert_eq!(Provider::from_name(provider.name()), Some(provider));
            assert!(Provider::NAMES.contains(provider.name()));
        }
    }

    #[test]
    fn keys_are_filed_per_provider_and_per_host() {
        assert_eq!(
            target(Provider::OpenRouter, None).account().as_deref(),
            Ok("provider:openrouter")
        );
        assert_eq!(
            target(Provider::Custom, Some("https://API.Groq.com/openai/v1"))
                .account()
                .as_deref(),
            Ok("endpoint:api.groq.com")
        );
        assert_eq!(
            target(Provider::Custom, Some("http://127.0.0.1:8080/v1"))
                .account()
                .as_deref(),
            Ok("endpoint:127.0.0.1:8080")
        );
        assert!(target(Provider::Ollama, None).account().is_err());
        assert!(
            target(Provider::Custom, Some("not a url"))
                .account()
                .is_err()
        );
    }

    #[test]
    fn the_environment_comes_before_the_store() {
        let openrouter = target(Provider::OpenRouter, None);
        let env = |var: &str| (var == "OPENROUTER_API_KEY").then(|| " sk-env ".to_owned());
        let found = find_key(&openrouter, env, |_| panic!("the store is not asked"));
        assert_eq!(
            found.map(|k| k.map(|(_, source)| source)),
            Ok(Some(KeySource::Environment("OPENROUTER_API_KEY")))
        );

        let found = find_key(&openrouter, no_env, |account| {
            assert_eq!(account, "provider:openrouter");
            Ok(Some(Secret::new("sk-store").unwrap()))
        });
        assert_eq!(
            found.map(|k| k.map(|(_, source)| source)),
            Ok(Some(KeySource::CredentialStore))
        );
    }

    #[test]
    fn a_missing_key_is_explained_where_one_is_needed() {
        let error = find_key(&target(Provider::DeepSeek, None), no_env, |_| Ok(None)).unwrap_err();
        assert!(
            error.contains("key set --provider deepseek") && error.contains("DEEPSEEK_API_KEY")
        );

        let error = find_key(&target(Provider::Anthropic, None), no_env, |_| {
            Err(secrets::Error::Unavailable("no Secret Service".into()))
        })
        .unwrap_err();
        assert!(error.contains("ANTHROPIC_API_KEY"), "{error}");

        let custom = target(Provider::Custom, Some("http://localhost:1234/v1"));
        assert!(matches!(find_key(&custom, no_env, |_| Ok(None)), Ok(None)));
        assert!(matches!(
            find_key(&custom, no_env, |_| Err(secrets::Error::Unavailable(
                String::new()
            ))),
            Ok(None)
        ));
        assert!(matches!(
            find_key(&target(Provider::Ollama, None), no_env, |_| panic!(
                "no key is used"
            )),
            Ok(None)
        ));
    }

    #[test]
    fn models_are_known_or_say_they_are_not() {
        let endpoint = target(Provider::Ollama, None).endpoint(None).unwrap();
        let limits = Limits::default();
        let (info, note) = model_info(Provider::DeepSeek, &endpoint, "deepseek-flash", &limits);
        assert!(info.has_limits() && info.price.is_some() && note.is_none());

        let (info, note) = model_info(Provider::Ollama, &endpoint, "qwen3", &limits);
        assert!(note.unwrap().contains("--context-window"));
        assert!(info.price.is_some(), "free");
        let (cloud, _) = model_info(Provider::Ollama, &endpoint, "glm-5:cloud", &limits);
        assert_eq!(cloud.price, None);

        let own = Limits {
            context_window: Some(16_000),
            max_cost: Some(1),
            ..limits
        };
        let (info, note) = model_info(Provider::Custom, &endpoint, "m", &own);
        assert_eq!((info.context_window, note), (Some(16_000), None));
        assert!(check_cost_limit(Provider::Custom, &info, &own).is_err());
        assert!(check_cost_limit(Provider::OpenRouter, &info, &own).is_ok());
        assert!(check_cost_limit(Provider::Custom, &info, &limits).is_ok());
    }

    #[test]
    fn a_bad_key_in_the_environment_is_refused() {
        let env = |_: &str| Some("sk with spaces".to_owned());
        let error = find_key(&target(Provider::OpenRouter, None), env, |_| Ok(None)).unwrap_err();
        assert!(error.starts_with("OPENROUTER_API_KEY: "), "{error}");
        assert!(!error.contains("with spaces"));
    }

    #[test]
    fn endpoints_use_the_preset_urls() {
        let endpoint = target(Provider::Ollama, None).endpoint(None).unwrap();
        assert_eq!(endpoint.base_url(), "http://localhost:11434/v1");
        assert_eq!(endpoint.kind(), ProviderKind::OpenAiCompatible);
        assert!(target(Provider::Anthropic, None).endpoint(None).is_err());
        assert!(
            target(Provider::Custom, Some("http://example.com/v1"))
                .endpoint(None)
                .is_err(),
            "plain http only to this machine"
        );
    }
}
