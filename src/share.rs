//! Session sharing via secret GitHub gists.

use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde_json::{Value, json};

const DEFAULT_API: &str = "https://api.github.com";

/// Uploads `content` as a secret gist using `GITHUB_TOKEN` or `GH_TOKEN`.
pub async fn share_gist(name: &str, content: &str) -> Result<String> {
    let token = std::env::var("GITHUB_TOKEN")
        .or_else(|_| std::env::var("GH_TOKEN"))
        .ok()
        .filter(|token| !token.trim().is_empty())
        .context("sharing needs GITHUB_TOKEN or GH_TOKEN (a GitHub token with gist scope)")?;
    let api = std::env::var("GITHUB_API_URL").unwrap_or_else(|_| DEFAULT_API.to_string());
    share_gist_at(&api, &token, name, content).await
}

/// Uploads to an explicit API base; used by tests.
pub async fn share_gist_at(api: &str, token: &str, name: &str, content: &str) -> Result<String> {
    let client = Client::builder()
        .build()
        .context("failed to create the HTTP client")?;
    let response = client
        .post(format!("{}/gists", api.trim_end_matches('/')))
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", "wind-pi")
        .json(&json!({
            "description": format!("wind-pi session: {name}"),
            "public": false,
            "files": { "session.md": { "content": content } },
        }))
        .send()
        .await
        .context("gist upload failed")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = body.chars().take(500).collect();
        bail!("github returned HTTP {status}: {preview}");
    }
    let value: Value = serde_json::from_str(&body).context("could not parse the gist response")?;
    value
        .get("html_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .context("the gist response has no html_url")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reports_a_missing_token() {
        // Environment may provide a token; only assert when it does not.
        if std::env::var("GITHUB_TOKEN").is_err() && std::env::var("GH_TOKEN").is_err() {
            let error = share_gist("n", "body").await.unwrap_err();
            assert!(error.to_string().contains("GITHUB_TOKEN"));
        }
    }
}
