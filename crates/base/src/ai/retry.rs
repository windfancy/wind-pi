//! Retry policy shared by every provider transport.
//!
//! Providers used to carry their own copy of "sleep a second, try once more",
//! which ignored `Retry-After` and turned a rate limit into a hard failure at
//! the second attempt. The policy lives here instead: one classification, one
//! backoff curve, one ceiling, so the four transports cannot drift apart.

use std::time::Duration;

use anyhow::{Result, bail};
use reqwest::{RequestBuilder, Response, StatusCode};

use crate::ai::openai::format_error_body;

/// One attempt plus two retries. Enough to ride out a rate limit or a flapping
/// gateway; more attempts mostly buy a longer stall before the same error.
pub const MAX_ATTEMPTS: u32 = 3;

/// First backoff step. Doubles per attempt.
pub const BASE_DELAY: Duration = Duration::from_millis(500);

/// Ceiling for a single wait, so three attempts cannot add up to minutes.
pub const MAX_DELAY: Duration = Duration::from_secs(8);

/// Longest `Retry-After` this client honors. Servers occasionally answer with
/// an hour; failing fast with the provider's own message is more useful than
/// blocking the turn for that long.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

/// How long to wait for the response head. The body is a stream and may
/// legitimately run for minutes, so this covers headers only — a silent
/// endpoint is a failure, a slow one is not.
pub const HEAD_TIMEOUT: Duration = Duration::from_secs(90);

/// Whether the status is worth another attempt.
pub fn is_transient(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
}

/// Whether an error means "the credential was not accepted".
///
/// This is the one non-transient failure that can be retried, because the
/// credential is the only part of the request that can change: `api_key_command`
/// may hand out a fresh token, and an expired one is the exact failure the
/// command exists for. A rejected key for any other reason (`401` without a
/// command configured) still fails on the first attempt.
///
pub fn is_auth_failure(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "http 401",
        "http 403",
        "invalid api key",
        "api key not valid",
        "api_key_invalid",
        "invalid_api_key",
        "authentication_error",
        "unrecognizedclientexception",
        "expired token",
        "token has expired",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

/// Wait before the next attempt, where `attempt` is the number of retries
/// already spent (0 for the first retry).
pub fn delay(attempt: u32, retry_after: Option<&str>) -> Duration {
    if let Some(server) = retry_after.and_then(parse_retry_after) {
        return server.min(MAX_RETRY_AFTER);
    }
    let factor = 1u32 << attempt.min(16);
    (BASE_DELAY * factor).min(MAX_DELAY)
}

/// `Retry-After` in delta-seconds form.
///
/// The HTTP-date form is ignored on purpose: neither transport we talk to sends
/// it, and a misparsed date would either skip the wait or wait for hours.
fn parse_retry_after(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

/// Reads `Retry-After` off a response, if the server sent one.
pub fn retry_after_of(response: &Response) -> Option<String> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// One attempt, with the response-head timeout applied.
///
/// Returns non-success responses too: a provider that needs the error body
/// (to downgrade an unsupported field, say) has to see it.
pub async fn send_once(build: impl FnOnce() -> RequestBuilder) -> Result<Response> {
    match tokio::time::timeout(HEAD_TIMEOUT, build().send()).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => {
            Err(anyhow::Error::new(error).context("request to the model endpoint failed"))
        }
        Err(_) => bail!(
            "the model endpoint sent no response within {}s",
            HEAD_TIMEOUT.as_secs()
        ),
    }
}

/// Sends a request, retrying transient failures with backoff.
///
/// `build` runs once per attempt because signing is time-sensitive: AWS SigV4
/// stamps the date into the headers, so a retry must re-sign rather than replay.
pub async fn send(mut build: impl FnMut() -> RequestBuilder) -> Result<Response> {
    let mut attempt = 0u32;
    loop {
        let response = match send_once(&mut build).await {
            Ok(response) => response,
            Err(error) => {
                if attempt + 1 < MAX_ATTEMPTS {
                    tokio::time::sleep(delay(attempt, None)).await;
                    attempt += 1;
                    continue;
                }
                return Err(error);
            }
        };
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = retry_after_of(&response);
        let text = response.text().await.unwrap_or_default();
        if is_transient(status) && attempt + 1 < MAX_ATTEMPTS {
            tokio::time::sleep(delay(attempt, retry_after.as_deref())).await;
            attempt += 1;
            continue;
        }
        bail!(
            "model endpoint returned HTTP {status}: {}",
            format_error_body(&text)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_only_what_can_succeed_later() {
        assert!(is_transient(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_transient(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_transient(StatusCode::REQUEST_TIMEOUT));
        // A rejected key or a malformed body never becomes valid by retrying.
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        ] {
            assert!(!is_transient(status), "{status} must not be retried");
        }
    }

    #[test]
    fn an_expired_credential_is_the_one_retryable_rejection() {
        assert!(is_auth_failure(
            "model endpoint returned HTTP 401 Unauthorized: invalid api key"
        ));
        assert!(is_auth_failure("HTTP 403 Forbidden: token has expired"));
        assert!(is_auth_failure(
            "model endpoint returned HTTP 400 Bad Request: API key not valid"
        ));
        // Unrelated failures must not trigger a credential refetch.
        assert!(!is_auth_failure(
            "model endpoint returned HTTP 400 Bad Request: bad model"
        ));
        assert!(!is_auth_failure("connection reset by peer"));
        assert!(!is_auth_failure(
            "the model endpoint sent no response within 90s"
        ));
    }

    #[test]
    fn backoff_doubles_and_stops_at_the_ceiling() {
        assert_eq!(delay(0, None), Duration::from_millis(500));
        assert_eq!(delay(1, None), Duration::from_secs(1));
        assert_eq!(delay(2, None), Duration::from_secs(2));
        assert_eq!(delay(9, None), MAX_DELAY);
        assert_eq!(delay(u32::MAX, None), MAX_DELAY);
    }

    #[test]
    fn server_retry_after_wins_over_backoff() {
        assert_eq!(delay(0, Some("7")), Duration::from_secs(7));
        assert_eq!(delay(2, Some(" 7 ")), Duration::from_secs(7));
    }

    #[test]
    fn absurd_or_unparsable_retry_after_is_bounded_or_ignored() {
        assert_eq!(delay(0, Some("3600")), MAX_RETRY_AFTER);
        // HTTP-date form and garbage fall back to the local curve.
        assert_eq!(delay(0, Some("Wed, 21 Oct 2015 07:28:00 GMT")), BASE_DELAY);
        assert_eq!(delay(0, Some("soon")), BASE_DELAY);
        assert_eq!(delay(0, Some("")), BASE_DELAY);
    }
}
