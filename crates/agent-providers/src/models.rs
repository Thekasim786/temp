//! What is known about models: context windows, output limits and prices.
//!
//! Three sources, in this order: what the user says, the table here (from the
//! providers' price and model pages, checked 2026-12-22), and the provider's own
//! model page over the network ([`lookup`]). A model none of them knows gets no
//! limits and no price: callers then assume little, and never show a made-up cost.

use std::io::Read;
use std::time::Duration;

use serde_json::Value;

use crate::anthropic;
use crate::client::Endpoint;
use crate::types::Usage;

/// The context window assumed for a model nobody knows: small enough for most
/// servers, large enough to work in.
const ASSUMED_CONTEXT: u32 = 32_768;
/// Output tokens asked for from a model whose limit is not known.
const ASSUMED_OUTPUT: u32 = 8_192;
/// Output tokens asked for at most by default: room for long edits and reasoning,
/// without setting aside a large part of the window for them.
const DEFAULT_OUTPUT: u32 = 32_000;

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
/// Largest model page read.
const MAX_PAGE_BYTES: u64 = 2 * 1024 * 1024;
/// Limits outside this are mistakes, not models.
const TOKENS: std::ops::RangeInclusive<u64> = 512..=100_000_000;

/// Prices in millionths of a dollar per million tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rates {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Rates {
    const fn times(self, n: u64) -> Self {
        Self {
            input: self.input * n,
            output: self.output * n,
            cache_read: self.cache_read * n,
            cache_write: self.cache_write * n,
        }
    }
}

/// What a request costs, which can depend on more than its token counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Price {
    Flat(Rates),
    /// Prompts over `above` tokens (cached ones included) cost `long`.
    BySize {
        short: Rates,
        above: u64,
        long: Rates,
    },
    /// Doubled in DeepSeek's peak hours: 01:00-04:00 and 06:00-10:00 UTC, Monday to
    /// Friday. (Chinese public holidays are not peak; the cost is overstated then.)
    DeepSeek(Rates),
}

impl Price {
    /// The cost of `usage` in billionths of a dollar, for a request made
    /// `unix_seconds` after 1970.
    pub fn cost(&self, usage: &Usage, unix_seconds: u64) -> u64 {
        let rates = match *self {
            Price::Flat(rates) => rates,
            Price::BySize { short, above, long } => {
                if usage.prompt_tokens() > above {
                    long
                } else {
                    short
                }
            }
            Price::DeepSeek(rates) if deepseek_peak(unix_seconds) => rates.times(2),
            Price::DeepSeek(rates) => rates,
        };
        let sum = [
            (usage.input_tokens, rates.input),
            (usage.output_tokens, rates.output),
            (usage.cache_read_tokens, rates.cache_read),
            (usage.cache_write_tokens, rates.cache_write),
        ]
        .iter()
        // Token counts come from the provider: any number must be safe.
        .map(|&(tokens, rate)| u128::from(tokens) * u128::from(rate))
        .sum::<u128>();
        u64::try_from(sum / 1_000).unwrap_or(u64::MAX)
    }
}

fn deepseek_peak(unix_seconds: u64) -> bool {
    // 1970-01-01 was a Thursday; days are counted from Monday.
    let weekday = (unix_seconds / 86_400 + 3) % 7;
    let hour = unix_seconds % 86_400 / 3_600;
    weekday < 5 && (matches!(hour, 1..=3) || matches!(hour, 6..=9))
}

/// What is known about one model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelInfo {
    /// Tokens a request and its answer may take together.
    pub context_window: Option<u32>,
    /// The most output tokens one answer may have.
    pub max_output: Option<u32>,
    pub price: Option<Price>,
}

impl ModelInfo {
    /// The window to plan with: the known one, or a cautious guess.
    pub fn window(&self) -> u32 {
        self.context_window.unwrap_or(ASSUMED_CONTEXT)
    }

    /// Output tokens to ask for: `wanted`, or a default, within the model's limits
    /// and at most half its window (a quarter by default), so the conversation fits.
    pub fn output_tokens(&self, wanted: Option<u32>) -> u32 {
        let limit = self.max_output.unwrap_or(u32::MAX);
        let tokens = match wanted {
            Some(tokens) => tokens.min(self.window() / 2),
            None => {
                let default = self.max_output.map_or(ASSUMED_OUTPUT, |_| DEFAULT_OUTPUT);
                default.min(self.window() / 4)
            }
        };
        tokens.min(limit).max(1)
    }

    /// `self`, with what it does not say taken from `other`.
    pub fn or(self, other: Self) -> Self {
        Self {
            context_window: self.context_window.or(other.context_window),
            max_output: self.max_output.or(other.max_output),
            price: self.price.or(other.price),
        }
    }

    pub fn has_limits(&self) -> bool {
        self.context_window.is_some() && self.max_output.is_some()
    }
}

/// Rates from an input and an output price, with Anthropic's cache write price
/// (1.25 times the input) and the cache read price given.
const fn claude(input: u64, output: u64, cache_read: u64) -> Price {
    Price::Flat(claude_rates(input, output, cache_read))
}

const fn claude_rates(input: u64, output: u64, cache_read: u64) -> Rates {
    Rates {
        input,
        output,
        cache_read,
        cache_write: input + input / 4,
    }
}

/// (model ID, context window, max output, price), sorted by ID.
type Known = (&'static str, u32, u32, Price);

const M: u32 = 1_000_000;
const ANTHROPIC: &[Known] = &[
    (
        "claude-fable-5",
        M,
        128_000,
        claude(10_000_000, 50_000_000, 1_000_000),
    ),
    (
        "claude-fable-5-1",
        M,
        128_000,
        claude(10_000_000, 50_000_000, 250_000),
    ),
    (
        "claude-fable-5-2",
        M,
        128_000,
        claude(8_000_000, 40_000_000, 200_000),
    ),
    (
        "claude-haiku-4-5",
        200_000,
        64_000,
        claude(1_000_000, 5_000_000, 100_000),
    ),
    (
        "claude-haiku-5-5",
        M,
        128_000,
        Price::BySize {
            short: claude_rates(100_000, 500_000, 10_000),
            above: 100_000,
            long: claude_rates(500_000, 2_500_000, 50_000),
        },
    ),
    (
        "claude-opus-4-6",
        M,
        128_000,
        claude(5_000_000, 25_000_000, 500_000),
    ),
    (
        "claude-opus-4-7",
        M,
        128_000,
        claude(5_000_000, 25_000_000, 500_000),
    ),
    (
        "claude-opus-4-8",
        M,
        128_000,
        claude(5_000_000, 25_000_000, 500_000),
    ),
    (
        "claude-opus-5",
        M,
        128_000,
        claude(5_000_000, 25_000_000, 500_000),
    ),
    (
        "claude-opus-5-5",
        M,
        128_000,
        claude(4_000_000, 20_000_000, 200_000),
    ),
    (
        "claude-opus-5-6",
        M,
        128_000,
        claude(4_000_000, 20_000_000, 200_000),
    ),
    (
        "claude-sonnet-4-6",
        M,
        128_000,
        claude(3_000_000, 15_000_000, 300_000),
    ),
    (
        "claude-sonnet-5",
        M,
        128_000,
        claude(2_000_000, 10_000_000, 200_000),
    ),
    (
        "claude-sonnet-5-5",
        M,
        128_000,
        claude(2_000_000, 10_000_000, 100_000),
    ),
    (
        "claude-sonnet-5-6",
        M,
        128_000,
        claude(2_000_000, 10_000_000, 100_000),
    ),
];

const DEEPSEEK_FLASH: Price = Price::DeepSeek(Rates {
    input: 150_000,
    output: 600_000,
    cache_read: 3_000,
    cache_write: 150_000,
});
const DEEPSEEK_PRO: Price = Price::DeepSeek(Rates {
    input: 660_000,
    output: 1_980_000,
    cache_read: 22_000,
    cache_write: 660_000,
});
const DEEPSEEK: &[Known] = &[
    ("deepseek-flash", M, 384_000, DEEPSEEK_FLASH),
    ("deepseek-v4-flash", M, 384_000, DEEPSEEK_FLASH),
    ("deepseek-v4-pro", M, 384_000, DEEPSEEK_PRO),
];

fn find(table: &[Known], model: &str) -> ModelInfo {
    table
        .binary_search_by(|known| known.0.cmp(model))
        .map(|i| {
            let (_, window, output, price) = table[i];
            ModelInfo {
                context_window: Some(window),
                max_output: Some(output),
                price: Some(price),
            }
        })
        .unwrap_or_default()
}

/// A model of Anthropic's own API. A dated ID ("claude-haiku-4-5-20251001") is the
/// model without its date.
pub fn anthropic_model(model: &str) -> ModelInfo {
    let undated = match model.rsplit_once('-') {
        Some((name, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => model,
    };
    find(ANTHROPIC, undated)
}

/// A model of DeepSeek's own API.
pub fn deepseek_model(model: &str) -> ModelInfo {
    find(DEEPSEEK, model)
}

/// Which model page a provider has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPage {
    /// Anthropic's Models API.
    Anthropic,
    /// OpenRouter's list of the providers behind a model (public: no key is sent).
    OpenRouter,
}

/// Asks the provider for a model's limits. Blocks for up to a few seconds.
pub fn lookup(endpoint: &Endpoint, page: ModelPage, model: &str) -> Result<ModelInfo, String> {
    let id = path_segments(model).ok_or("the model ID has unexpected characters")?;
    let (url, key) = match page {
        ModelPage::Anthropic => (
            format!("{}/v1/models/{id}", endpoint.base_url()),
            endpoint.key(),
        ),
        ModelPage::OpenRouter => (
            format!("{}/models/{id}/endpoints", endpoint.base_url()),
            None,
        ),
    };
    let mut request = endpoint
        .http()
        .get(url)
        .config()
        .timeout_global(Some(LOOKUP_TIMEOUT))
        .build();
    if let Some(key) = key {
        request = request
            .header("x-api-key", key)
            .header("anthropic-version", anthropic::API_VERSION);
    }
    let response = request.call().map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    let mut text = String::new();
    response
        .into_body()
        .into_with_config()
        .limit(MAX_PAGE_BYTES)
        .reader()
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    let page_value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok(match page {
        ModelPage::Anthropic => ModelInfo {
            context_window: tokens(page_value.get("max_input_tokens")),
            max_output: tokens(page_value.get("max_tokens")),
            price: None,
        },
        ModelPage::OpenRouter => openrouter_info(&page_value),
    })
}

/// The model ID as URL path segments, if it holds only what model IDs hold.
fn path_segments(model: &str) -> Option<&str> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'~');
    let ok = model
        .split('/')
        .all(|s| !s.is_empty() && s != "." && s != ".." && s.bytes().all(plain));
    ok.then_some(model)
}

fn tokens(value: Option<&Value>) -> Option<u32> {
    let n = value?.as_u64().filter(|n| TOKENS.contains(n))?;
    u32::try_from(n).ok()
}

/// OpenRouter sends a request to a provider it fits, so the largest limits count.
/// There is no price here: every answer says what it cost.
fn openrouter_info(page: &Value) -> ModelInfo {
    let endpoints = page
        .pointer("/data/endpoints")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let largest = |key: &str| endpoints.iter().filter_map(|e| tokens(e.get(key))).max();
    ModelInfo {
        context_window: largest("context_length"),
        max_output: largest("max_completion_tokens"),
        price: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::client::{ApiKey, ProviderKind};

    fn usage(input: u64, output: u64, read: u64, write: u64) -> Usage {
        Usage {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: read,
            cache_write_tokens: write,
            ..Usage::default()
        }
    }

    #[test]
    fn tables_are_sorted_and_found_by_id() {
        for table in [ANTHROPIC, DEEPSEEK] {
            assert!(table.is_sorted_by(|a, b| a.0 < b.0));
        }
        let opus = anthropic_model("claude-opus-5-6");
        assert_eq!(opus.context_window, Some(1_000_000));
        assert_eq!(
            anthropic_model("claude-haiku-4-5-20251001").context_window,
            Some(200_000)
        );
        assert_eq!(anthropic_model("claude-next"), ModelInfo::default());
        assert!(deepseek_model("deepseek-v4-pro").price.is_some());
    }

    #[test]
    fn costs_follow_the_price_pages() {
        // $4 in, $20 out, $0.20 cache read, $5 cache write, per million.
        let opus = anthropic_model("claude-opus-5-6").price.unwrap();
        let million = 1_000_000;
        assert_eq!(opus.cost(&usage(million, 0, 0, 0), 0), 4_000_000_000);
        assert_eq!(opus.cost(&usage(0, 1_000, 0, 0), 0), 20_000_000);
        assert_eq!(opus.cost(&usage(0, 0, million, million), 0), 5_200_000_000);
        // The whole prompt decides Haiku's price, cached or not.
        let haiku = anthropic_model("claude-haiku-5-5").price.unwrap();
        assert_eq!(haiku.cost(&usage(100_000, 0, 0, 0), 0), 10_000_000);
        assert_eq!(haiku.cost(&usage(1, 0, 100_000, 0), 0), 5_000_500);
        // A nonsense count from a provider does not overflow.
        assert_eq!(opus.cost(&usage(u64::MAX, u64::MAX, 0, 0), 0), u64::MAX);
    }

    #[test]
    fn deepseek_costs_double_in_peak_hours() {
        let price = deepseek_model("deepseek-flash").price.unwrap();
        // 2026-12-22 is a Tuesday.
        let midnight = 1_797_897_600;
        assert_eq!(midnight % 86_400, 0);
        let at = |hour: u64| price.cost(&usage(1_000_000, 0, 0, 0), midnight + hour * 3_600);
        assert_eq!(
            (at(0), at(1), at(4)),
            (150_000_000, 300_000_000, 150_000_000)
        );
        assert_eq!((at(6), at(10)), (300_000_000, 150_000_000));
        let saturday = midnight + 4 * 86_400 + 2 * 3_600;
        assert_eq!(
            price.cost(&usage(1_000_000, 0, 0, 0), saturday),
            150_000_000
        );
    }

    #[test]
    fn output_tokens_fit_the_model() {
        let opus = anthropic_model("claude-opus-5-6");
        assert_eq!(opus.output_tokens(None), 32_000);
        assert_eq!(opus.output_tokens(Some(500_000)), 128_000);
        assert_eq!(opus.output_tokens(Some(100)), 100);
        let unknown = ModelInfo::default();
        assert_eq!(unknown.output_tokens(None), 8_192);
        let small = ModelInfo {
            context_window: Some(8_000),
            ..unknown
        };
        assert_eq!(small.output_tokens(None), 2_000);
        assert_eq!(small.output_tokens(Some(100_000)), 4_000);
        assert_eq!(small.or(opus).max_output, Some(128_000));
        assert_eq!(small.or(opus).context_window, Some(8_000));
    }

    #[test]
    fn model_pages_are_read_with_care() {
        let page = json!({"data": {"endpoints": [
            {"context_length": 131072, "max_completion_tokens": null},
            {"context_length": 1000000, "max_completion_tokens": 65536},
            {"context_length": -5, "max_completion_tokens": 9e30},
            "junk",
        ]}});
        let info = openrouter_info(&page);
        assert_eq!(info.context_window, Some(1_000_000));
        assert_eq!(info.max_output, Some(65_536));
        assert_eq!(openrouter_info(&json!([])), ModelInfo::default());
        for bad in ["a/../b", "a//b", "a?x=1", "a b", "", "a#b", "%2e%2e"] {
            assert_eq!(path_segments(bad), None, "{bad}");
        }
        assert!(path_segments("z-ai/glm-5.3:free").is_some());
    }

    /// The real model pages. Needs the network: `cargo test -p agent-providers -- --ignored`.
    #[test]
    #[ignore]
    fn openrouter_knows_its_models() {
        // The key must not be needed; a wrong one would be refused if it were sent.
        let key = ApiKey::new("sk-not-a-key").unwrap();
        let endpoint = Endpoint::new(
            ProviderKind::OpenAiCompatible,
            "https://openrouter.ai/api/v1",
            Some(key),
        )
        .unwrap();
        let info = lookup(
            &endpoint,
            ModelPage::OpenRouter,
            "anthropic/claude-opus-5.6",
        )
        .unwrap();
        assert_eq!(info.context_window, Some(1_000_000));
        assert!(info.has_limits());
        assert!(lookup(&endpoint, ModelPage::OpenRouter, "no/such-model").is_err());
    }
}
