use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
pub type Config = BTreeMap<String, Pool>;
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Pool {
    pub keys: Vec<String>,
    pub models: Vec<String>,
    #[serde(default)]
    pub include_paid: bool,
    #[serde(default)]
    pub disabled: bool,
    #[serde(skip)]
    pub cooldown: BTreeMap<usize, Instant>,
}
pub fn enabled_model_ids(config: &Config) -> Vec<String> {
    config.iter()
        .filter(|(_, pool)| !pool.disabled)
        .flat_map(|(provider, pool)| pool.models.iter()
            .filter(move |model| !retired_model(provider, model))
            .map(move |model| format!("{provider}/{model}")))
        .collect()
}
pub const TOKEN: &str = "deepseek/deepseek-v4.1-flash-1214-free";
pub const PROVIDERS: &[&str] = &[
    "Google",
    "DeepSeek",
    "TokenRouter",
    "APInex",
    "Groq",
    "OpenRouter",
    "Kilo",
    "NVIDIA",
    "SambaNova",
    "Cohere",
    "Z.ai",
    "BigModel",
    "Cloudflare",
    "Ollama",
    "OpenCode",
    "Antigravity",
];
pub fn curated(p: &str) -> bool {
    matches!(p, "Cohere" | "Z.ai" | "BigModel" | "Cloudflare")
}
/// Providers backed by an installed CLI and its own sign-in, not Relay-held keys.
pub fn cli_provider(p: &str) -> bool {
    matches!(p, "OpenCode" | "Antigravity")
}
pub fn exempt_keys(p: &str) -> bool {
    p == "Ollama" || cli_provider(p)
}
/// Retired models stay hidden even if an older CLI catalog or saved config lists them.
pub fn retired_model(provider: &str, id: &str) -> bool {
    provider == "OpenCode" && id == "opencode/nemotron-3.5-lightning-free"
}
const CLOUDFLARE: &str = "https://api.cloudflare.com/client/v4/accounts";
const OLLAMA: &str = "http://127.0.0.1:11434/v1";

pub fn reasoning_levels(id: &str) -> &'static [&'static str] {
    match id {
        "DeepSeek/deepseek-flash" | "DeepSeek/deepseek-v4-flash" | "DeepSeek/deepseek-v4-pro" => {
            &["none", "low", "high", "max"]
        }
        "Google/gemini-helium" => &["minimal", "low", "medium", "high", "xhigh"],
        "Google/gemini-4-neon" | "Google/gemini-4-hydrogen" => &["low", "medium", "high", "xhigh"],
        "Google/gemini-3.6-flash"
        | "Google/gemini-3.5-flash-lite"
        | "Google/gemini-3.1-flash-lite"
        | "Google/gemini-3-flash-preview" => &["minimal", "low", "medium", "high"],
        "Google/gemini-2.5-flash-lite" | "Groq/qwen/qwen3.8-27b" => {
            &["none", "low", "medium", "high"]
        }
        "Google/gemini-4-carbon"
        | "Google/gemini-3.8-flash"
        | "Google/gemini-3.1-pro-preview"
        | "Groq/openai/gpt-oss-20b"
        | "Groq/openai/gpt-oss-120b"
        | "SambaNova/gpt-oss-120b"
        | "Ollama/gpt-oss:latest"
        | "Ollama/gpt-oss:20b"
        | "Ollama/gpt-oss:120b"
        | "Ollama/gpt-oss" => &["low", "medium", "high"],
        "Google/gemini-3-pro-preview" => &["low", "high"],
        "OpenCode/opencode/deepseek-v4.1-flash-free" => &["low", "high", "max"],
        "OpenCode/opencode/hy4-flash-free" => &["none", "high"],
        "OpenCode/opencode/muse-ember-1.1-free" => {
            &["minimal", "low", "medium", "high", "xhigh", "max"]
        }
        "OpenCode/opencode/nemotron-3.5-super-vl-free" => {
            &["none", "minimal", "low", "medium", "high", "xhigh"]
        }
        "Antigravity/gemini-helium" | "Antigravity/gemini-4-hydrogen" => {
            &["low", "medium", "high", "xhigh"]
        }
        _ => &[],
    }
}

fn cloudflare_key(key: &str) -> Result<(&str, &str)> {
    key.split_once(':')
        .filter(|(account, token)| {
            account.len() == 32
                && account.bytes().all(|b| b.is_ascii_hexdigit())
                && !token.is_empty()
                && !token.contains(':')
        })
        .ok_or_else(|| anyhow::anyhow!("Use Cloudflare account ID:API token"))
}

fn base(p: &str) -> Result<&'static str> {
    Ok(match p {
        "Google" => "https://generativelanguage.googleapis.com/v1beta/openai",
        "DeepSeek" => "https://api.deepseek.com/v1",
        "TokenRouter" => "https://api.tokenrouter.com/v1",
        "APInex" => "https://api.apinex.bond/v1",
        "Groq" => "https://api.groq.com/openai/v1",
        "OpenRouter" => "https://openrouter.ai/api/v1",
        "Kilo" => "https://api.kilo.ai/api/gateway",
        "NVIDIA" => "https://integrate.api.nvidia.com/v1",
        "SambaNova" => "https://api.sambanova.ai/v1",
        "Cohere" => "https://api.cohere.ai/compatibility/v1",
        "Z.ai" => "https://api.z.ai/api/paas/v4",
        "BigModel" => "https://open.bigmodel.cn/api/paas/v4",
        "Cloudflare" => CLOUDFLARE,
        "Ollama" => OLLAMA,
        _ => bail!("Unknown provider"),
    })
}
pub fn free_models(provider: &str) -> &'static [&'static str] {
    match provider {
        "Google" => &[
            "gemini-helium",
            "gemini-4-hydrogen",
            "gemini-3.8-flash",
            "gemini-3.6-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-flash-lite",
            "gemini-2.5-flash-lite",
            "gemini-3-flash-preview",
        ],
        "TokenRouter" => &[TOKEN],
        "APInex" => &[
            "free/deepseek-v4.1-flash-1214",
            "free/qwen4-35B-A3B",
            "free/kimi-k3",
            "free/glm-5.3-flash",
        ],
        "Groq" => &[
            "openai/gpt-oss-120b",
            "openai/gpt-oss-20b",
            "qwen/qwen3.8-27b",
        ],
        "OpenRouter" | "Kilo" => &[
            "openrouter/free",
            "google/gemma-4-31b-it:free",
            "google/gemma-4-26b-a4b-it:free",
            "nvidia/nemotron-3-ultra-550b-a55b:free",
            "nvidia/nemotron-3.5-lightning:free",
            "recursive/flint-v1.1:free",
            "prime-intellect/intellect-4:free",
        ],
        "NVIDIA" => &["nvidia/nemotron-3-ultra-550b-a55b"],
        "SambaNova" => &["gpt-oss-120b"],
        "Cohere" => &["command-a-03-2025", "command-a-plus-05-2026"],
        "Z.ai" => &["glm-4.7-flash", "glm-4.5-flash"],
        "BigModel" => &["glm-4.7-flash"],
        "Cloudflare" => &[
            "@cf/zai-org/glm-4.7-flash",
            "@cf/meta/llama-3.3-70b-instruct-fp8-fast",
        ],
        "Ollama" => &[
            "qwen3:latest",
            "qwen3:4b",
            "qwen3:8b",
            "qwen3:14b",
            "qwen3:32b",
            "qwen3-coder:latest",
            "qwen3-coder:30b",
            "gpt-oss:latest",
            "gpt-oss:20b",
            "gpt-oss:120b",
            "llama3.1:latest",
            "llama3.1:8b",
        ],
        "OpenCode" => &[
            "opencode/big-pickle",
            "opencode/deepseek-v4.1-flash-free",
            "opencode/flint-v1.1-free",
            "opencode/hy4-flash-free",
            "opencode/iceman-free",
            "opencode/mimo-v2.6-flash-free",
            "opencode/muse-ember-1.1-free",
            "opencode/nemotron-3.5-super-vl-free",
        ],
        "Antigravity" => &["gemini-helium", "gemini-4-hydrogen"],
        _ => &[],
    }
}
pub fn validate(c: &Config) -> Result<()> {
    for (p, b) in c {
        if cli_provider(p) {
            ensure!(b.keys.is_empty(), "{p} uses its CLI sign-in, not API keys");
        } else {
            base(p)?;
            if p == "Cloudflare" {
                for key in &b.keys {
                    cloudflare_key(key)?;
                }
            }
            if p == "Ollama" {
                ensure!(b.keys.is_empty(), "Local Ollama needs no keys");
            }
            ensure!(
                b.keys.iter().enumerate().all(|(i, k)| !k.trim().is_empty()
                    && !b.keys[..i].contains(k)
                    && k.bytes().all(|v| v.is_ascii_graphic())),
                "Check for empty, invalid or duplicate keys in {p}"
            );
            ensure!(
                exempt_keys(p) || b.models.is_empty() || !b.keys.is_empty(),
                "Add a key for {p}"
            );
        }
        ensure!(
            b.models.iter().all(|m| b.allows(p, m)),
            "Unsupported model for {p}"
        );
    }
    Ok(())
}
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}
impl Pool {
    fn allows(&self, provider: &str, id: &str) -> bool {
        if cli_provider(provider) {
            return !id.is_empty()
                && id.trim() == id
                && !id.chars().any(|c| c.is_control() || c.is_whitespace())
                && !retired_model(provider, id);
        }
        free_models(provider).contains(&id)
            || (provider != "TokenRouter"
                && !curated(provider)
                && self.include_paid
                && !id.trim().is_empty())
    }

    pub async fn fetch(&mut self, p: &str) -> Result<Vec<String>> {
        self.fetch_impl(p, false).await
    }

    pub async fn refresh(&mut self, p: &str) -> Result<Vec<String>> {
        self.fetch_impl(p, true).await
    }

    async fn fetch_impl(&mut self, p: &str, refresh: bool) -> Result<Vec<String>> {
        if cli_provider(p) {
            let ids = crate::cli::catalog_ids(p, refresh).await?;
            let mut ids: Vec<_> = ids
                .into_iter()
                .filter(|id| self.allows(p, id))
                .collect();
            ids.sort();
            ids.dedup();
            return Ok(ids);
        }
        if curated(p) {
            if p == "Cloudflare" {
                for key in &self.keys {
                    cloudflare_key(key)?;
                }
            }
            return Ok(free_models(p).iter().map(|id| id.to_string()).collect());
        }
        let v = self.request(&client(), base(p)?, None).await?;
        let list = v["data"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Provider returned an unexpected catalog"))?;
        let mut ids: Vec<_> = list
            .iter()
            .filter_map(|m| m["id"].as_str())
            .map(|id| id.strip_prefix("models/").unwrap_or(id))
            .filter(|id| self.allows(p, id))
            .map(String::from)
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }
    pub async fn chat(&mut self, http: &reqwest::Client, p: &str, body: &Value) -> Result<Value> {
        let model = body["model"].as_str().unwrap_or("");
        ensure!(
            self.allows(p, model) && self.models.iter().any(|m| m == model),
            "Model is disabled"
        );
        self.request(http, base(p)?, Some(body)).await
    }
    async fn request(
        &mut self,
        http: &reqwest::Client,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        // Never forward local prompts through a system HTTP proxy.
        let local_http;
        let http = if url == OLLAMA {
            local_http = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            &local_http
        } else {
            http
        };
        let mut failure = "All keys are cooling down. Retry shortly.".to_owned();
        // Local Ollama has one unauthenticated endpoint and no stored keys.
        let keys = self.keys.iter().map(String::as_str);
        let local = (url == OLLAMA).then_some("");
        for (i, key) in keys.chain(local).enumerate() {
            let (endpoint, token) = if url == CLOUDFLARE {
                let (account, token) = cloudflare_key(key)?;
                (format!("{url}/{account}/ai/v1"), token)
            } else {
                (url.to_owned(), key)
            };
            if self.cooldown.get(&i).is_some_and(|t| *t > Instant::now()) {
                continue;
            }
            let req = match body {
                None => http
                    .get(format!("{endpoint}/models"))
                    .timeout(Duration::from_secs(15)),
                Some(b) => http
                    .post(format!("{endpoint}/chat/completions"))
                    .json(b)
                    .timeout(Duration::from_secs(180)),
            };
            let mut delay = 30;
            let req = if url == OLLAMA {
                req
            } else {
                req.bearer_auth(token)
            };
            match req.send().await {
                Err(_) => failure = "Connection failed or timed out".into(),
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if let Some(n) = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                    {
                        delay = n.clamp(1, 86400)
                    }
                    let data = resp.json::<Value>().await.unwrap_or_default();
                    if (200..300).contains(&status) && data.is_object() && data["error"].is_null() {
                        return Ok(data);
                    }
                    let msg = data["error"].to_string().to_lowercase();
                    let key_error = [
                        "api key not valid",
                        "api_key_invalid",
                        "invalid_api_key",
                        "rate_limit",
                        "quota exceeded",
                        "insufficient_balance",
                    ]
                    .iter()
                    .any(|s| msg.contains(s));
                    ensure!(
                        matches!(status,401..=403|408|429|500..=599|200..=299) || key_error,
                        "Provider rejected the request (HTTP {status}). Check model and context length."
                    );
                    failure = format!("No usable key. Last response was HTTP {status}.");
                }
            }
            self.cooldown
                .insert(i, Instant::now() + Duration::from_secs(delay));
        }
        bail!("{failure}")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_coverage() {
        for &p in PROVIDERS {
            assert!(
                include_str!("ui.html").contains(&format!("'{p}':["))
                    || include_str!("ui.html").contains(&format!(" {p}:["))
            );
            if p == "DeepSeek" {
                continue;
            }
            let key = if p == "Cloudflare" {
                "0123456789abcdef0123456789abcdef:fake"
            } else {
                "fake"
            };
            let pool = Pool {
                keys: if exempt_keys(p) {
                    vec![]
                } else {
                    vec![key.into()]
                },
                models: free_models(p).iter().map(|x| x.to_string()).collect(),
                ..Default::default()
            };
            assert!(!pool.models.is_empty());
            if cli_provider(p) {
                assert!(pool.allows(p, "opencode/new-model"));
                assert!(!pool.allows(p, ""));
                assert!(!pool.allows(p, "bad model"));
                if p == "OpenCode" {
                    assert!(!pool.allows(p, "opencode/nemotron-3.5-lightning-free"));
                    assert!(free_models(p).contains(&"opencode/nemotron-3.5-super-vl-free"));
                }
            } else {
                assert!(!pool.allows(p, "unverified"));
            }
            validate(&Config::from([(p.into(), pool)])).unwrap();
        }
        assert!(cloudflare_key("../account:token").is_err());
        assert!(cloudflare_key("0123456789abcdef0123456789abcdef:").is_err());
    }
    #[test]
    fn strict_free_filter() {
        let mut pool: Pool =
            serde_json::from_value(serde_json::json!({"keys":[],"models":[]})).unwrap();
        assert!(pool.allows("TokenRouter", TOKEN));
        assert!(!pool.allows("TokenRouter", "other-free"));
        assert!(!pool.allows("DeepSeek", TOKEN));
        assert!(!pool.allows("Google", "gemini-4-carbon"));
        assert!(pool.allows("Google", "gemini-helium"));
        pool.include_paid = true;
        assert!(pool.allows("Google", "gemini-4-carbon"));
        assert!(pool.allows("DeepSeek", "deepseek-v4-pro"));
        assert!(!pool.allows("TokenRouter", "other-free"));
    }
    #[tokio::test]
    async fn rotates_and_cools_down() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for (key, code) in [
                ("first", 429),
                ("second", 401),
                ("third", 200),
                ("third", 200),
                ("third", 400),
            ] {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = [0; 4096];
                let n = s.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(req.contains(&format!("Bearer {key}")));
                assert!(req.contains("same-model"));
                s.write_all(
                    format!(
                        "HTTP/1.1 {code} Mock\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            }
        });
        let mut pool = Pool {
            keys: vec![
                "first".into(),
                "second".into(),
                "third".into(),
                "fourth".into(),
            ],
            ..Default::default()
        };
        let http = client();
        for ok in [true, true, false] {
            assert_eq!(
                pool.request(
                    &http,
                    &format!("http://{addr}"),
                    Some(&serde_json::json!({"model":"same-model"}))
                )
                .await
                .is_ok(),
                ok
            );
        }
        server.await.unwrap();
        assert_eq!(pool.cooldown.len(), 2);
    }
}
