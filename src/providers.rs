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
    #[serde(skip)]
    pub cooldown: BTreeMap<usize, Instant>,
}
pub const TOKEN: &str = "deepseek/deepseek-v4.1-flash-1214-free";
fn base(p: &str) -> Result<&'static str> {
    Ok(match p {
        "Google" => "https://generativelanguage.googleapis.com/v1beta/openai",
        "DeepSeek" => "https://api.deepseek.com/v1",
        "TokenRouter" => "https://api.tokenrouter.com/v1",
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
        _ => &[],
    }
}
pub fn validate(c: &Config) -> Result<()> {
    for (p, b) in c {
        base(p)?;
        ensure!(
            b.keys.iter().enumerate().all(|(i, k)| !k.trim().is_empty()
                && !b.keys[..i].contains(k)
                && k.bytes().all(|v| v.is_ascii_graphic())),
            "Check for empty, invalid or duplicate keys in {p}"
        );
        ensure!(
            b.models.is_empty() || !b.keys.is_empty(),
            "Add a key for {p}"
        );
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
        free_models(provider).contains(&id)
            || (provider != "TokenRouter" && self.include_paid && !id.trim().is_empty())
    }

    pub async fn fetch(&mut self, p: &str) -> Result<Vec<String>> {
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
        let mut failure = "All keys are cooling down. Retry shortly.".to_owned();
        for (i, key) in self.keys.iter().enumerate() {
            if self.cooldown.get(&i).is_some_and(|t| *t > Instant::now()) {
                continue;
            }
            let req = match body {
                None => http
                    .get(format!("{url}/models"))
                    .timeout(Duration::from_secs(15)),
                Some(b) => http
                    .post(format!("{url}/chat/completions"))
                    .json(b)
                    .timeout(Duration::from_secs(180)),
            };
            let mut delay = 30;
            match req.bearer_auth(key).send().await {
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
