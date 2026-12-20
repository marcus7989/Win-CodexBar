//! Public billing budgets use only the key explicitly saved for Mistral.
use super::{MistralProvider, SUBSCRIPTION_TIMEOUT, SubscriptionBudgets, subscription};
use crate::core::{
    FetchContext, ProviderError, ProviderFetchResult, RateWindow, SourceMode, UsageSnapshot,
};
use reqwest::{RequestBuilder, StatusCode, header::HeaderValue};
use std::time::Duration;

#[cfg(test)]
#[path = "budget_tests.rs"]
mod tests;

pub(super) fn use_api(ctx: &FetchContext) -> bool {
    ctx.source_mode == SourceMode::OAuth
        || (ctx.source_mode == SourceMode::Auto
            && ctx.api_key.is_some()
            && !ctx.token_account_isolated)
}

fn request(ctx: &FetchContext) -> Result<RequestBuilder, ProviderError> {
    if ctx.token_account_isolated {
        return Err(ProviderError::AuthRequired);
    }
    let key = ctx
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or(ProviderError::AuthRequired)?;
    let mut header = HeaderValue::from_str(key).map_err(|_| ProviderError::AuthRequired)?;
    header.set_sensitive(true);
    let client = crate::core::credentialed_http_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    Ok(client
        .get("https://api.mistral.ai/v1/billing/budget")
        .header("Accept", "application/json")
        .header("x-api-key", header))
}

pub(super) async fn fetch(ctx: &FetchContext) -> Result<ProviderFetchResult, ProviderError> {
    let timeout = SUBSCRIPTION_TIMEOUT.min(Duration::from_secs(ctx.web_timeout));
    read_budget(timeout, request(ctx)?.send()).await
}

async fn read_budget(
    timeout: Duration,
    response: impl Future<Output = reqwest::Result<reqwest::Response>>,
) -> Result<ProviderFetchResult, ProviderError> {
    tokio::time::timeout(timeout, async {
        let response = response.await?;
        check_status(response.status())?;
        parse(&response.bytes().await?)
    })
    .await
    .map_err(|_| ProviderError::Timeout)?
}

fn check_status(status: StatusCode) -> Result<(), ProviderError> {
    match status {
        StatusCode::OK => Ok(()),
        StatusCode::UNAUTHORIZED => Err(ProviderError::AuthRequired),
        StatusCode::FORBIDDEN => Err(ProviderError::Other(
            "Mistral budget HTTP 403. Check organization access, assigned seat and active billing month.".into(),
        )),
        _ => Err(ProviderError::Other(format!(
            "Mistral budget HTTP {}",
            status.as_u16()
        ))),
    }
}

fn parse(body: &[u8]) -> Result<ProviderFetchResult, ProviderError> {
    let invalid = || ProviderError::Parse("No usable Mistral budget".into());
    let data: serde_json::Value = serde_json::from_slice(body).map_err(|_| invalid())?;
    let budgets = SubscriptionBudgets {
        api: subscription::api_budget(&data["api_budget"]),
        vibe: subscription::api_budget(&data["vibe_budget"]),
    };
    if budgets.api.is_none() && budgets.vibe.is_none() {
        return Err(invalid());
    }
    // Windows requires a primary row. Vibe remains a separate monthly window.
    let mut usage = UsageSnapshot::new(RateWindow::informational("No API budget"));
    MistralProvider::attach_budgets(&mut usage, budgets);
    Ok(ProviderFetchResult::new(usage, "api"))
}
