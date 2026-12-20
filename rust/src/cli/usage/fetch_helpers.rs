//! Fetch plumbing shared by the text, JSON, and toon output paths.

use std::future::Future;
use std::sync::LazyLock;
use std::time::Duration;

use tokio::time::Instant;

use super::UsageCommand;
use super::render::{
    render_brief_text, render_json_result, render_text_error, render_text_with_status,
};
use crate::cli::fetch_context::populate_api_region_from_settings;
use crate::cli_usage_cache;
use crate::core::{
    FetchContext, ProviderError, ProviderFetchResult, ProviderId, SourceMode, TokenAccountKind,
    TokenAccountOverride, TokenAccountStore, TokenAccountSupport, apply_cookie_off,
    instantiate_provider,
};
use crate::settings::{ApiKeys, ManualCookies, Settings};
use crate::status::{ProviderStatus as StatusInfo, fetch_provider_status};

/// Longest the command waits for several providers. Without it one hanging
/// provider holds back every answer.
pub(super) const COMMAND_DEADLINE: Duration = Duration::from_secs(35);

/// `fetch`, or [`ProviderError::Timeout`] if it has not answered by `deadline`.
async fn within_deadline<T>(
    deadline: Option<Instant>,
    fetch: impl Future<Output = Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    let Some(deadline) = deadline else {
        return fetch.await;
    };
    tokio::time::timeout_at(deadline, fetch)
        .await
        .unwrap_or(Err(ProviderError::Timeout))
}

/// `source_label_suffix` is appended to the source label of the usage that
/// answers (for example ` (claude-swap fallback)`); pass `""` for none.
pub async fn fetch_provider_text_output(
    provider_id: ProviderId,
    command: &UsageCommand,
    source_label_suffix: &str,
) -> String {
    match fetch_provider_result(provider_id, command, source_label_suffix).await {
        Ok((result, status)) => {
            if command.brief {
                render_brief_text(provider_id, &result)
            } else {
                render_text_with_status(
                    provider_id,
                    &result,
                    status.as_ref(),
                    command.use_color,
                    command.weekly_work_days,
                )
            }
        }
        Err(e) => match app_cache_fallback(provider_id, command, &e).await {
            Some(mut fallback) => {
                fallback.result.source_label.push_str(source_label_suffix);
                render_app_cache_text(provider_id, command, &fallback)
            }
            None => render_text_error(provider_id, &e.to_string(), command.use_color),
        },
    }
}

pub async fn fetch_provider_json_output(
    provider_id: ProviderId,
    command: &UsageCommand,
    source_label_suffix: &str,
) -> serde_json::Value {
    match fetch_provider_result(provider_id, command, source_label_suffix).await {
        Ok((result, status)) => render_json_result(
            provider_id,
            result,
            status.as_ref(),
            command.weekly_work_days,
        ),
        Err(e) => match app_cache_fallback(provider_id, command, &e).await {
            Some(mut fallback) => {
                fallback.result.source_label.push_str(source_label_suffix);
                render_app_cache_json(provider_id, command, fallback)
            }
            None => crate::cli::error_kind::usage_error_row(provider_id, &e),
        },
    }
}

/// Usage served from the desktop app's cache after a failed fetch.
pub(super) struct AppCacheFallback {
    pub(super) result: ProviderFetchResult,
    pub(super) age_seconds: i64,
    pub(super) status: Option<StatusInfo>,
}

/// The app-cache answer for a failed default-account fetch (upstream
/// `CLIUsageCache.fallbackReader`), or `None` to report the error.
pub(super) async fn app_cache_fallback(
    provider_id: ProviderId,
    command: &UsageCommand,
    error: &anyhow::Error,
) -> Option<AppCacheFallback> {
    let provider_error = error.downcast_ref::<crate::core::ProviderError>()?;
    let hit = cli_usage_cache::fallback_hit(
        command.app_cache_gate(),
        provider_id,
        provider_error,
        command.app_cache_path.as_deref(),
        chrono::Utc::now(),
    )?;
    let status = if command.fetch_status {
        fetch_provider_status(provider_id).await
    } else {
        None
    };
    Some(AppCacheFallback {
        // Cached rows can be up to MAXIMUM_AGE_SECONDS old, so they must not
        // feed pace or run-out advice.
        result: ProviderFetchResult::new(hit.usage, cli_usage_cache::SOURCE_LABEL)
            .with_non_authoritative_pace(),
        age_seconds: hit.age_seconds,
        status,
    })
}

pub(super) fn render_app_cache_json(
    provider_id: ProviderId,
    command: &UsageCommand,
    fallback: AppCacheFallback,
) -> serde_json::Value {
    let mut row = render_json_result(
        provider_id,
        fallback.result,
        fallback.status.as_ref(),
        command.weekly_work_days,
    );
    row["ageSeconds"] = serde_json::json!(fallback.age_seconds);
    row
}

pub(super) fn render_app_cache_text(
    provider_id: ProviderId,
    command: &UsageCommand,
    fallback: &AppCacheFallback,
) -> String {
    let note = app_cache_note(fallback.age_seconds);
    if command.brief {
        return format!(
            "{} ({note})",
            render_brief_text(provider_id, &fallback.result)
        );
    }
    let mut text = render_text_with_status(
        provider_id,
        &fallback.result,
        fallback.status.as_ref(),
        command.use_color,
        command.weekly_work_days,
    );
    text.push_str(&format!("\n  {note}"));
    text
}

fn app_cache_note(age_seconds: i64) -> String {
    let age = if age_seconds < 60 {
        format!("{age_seconds}s")
    } else {
        format!("{}m", age_seconds / 60)
    };
    format!(
        "Cached by the CodexBar app {age} ago (credentials could not be decrypted in this session)."
    )
}

pub async fn fetch_provider_result(
    provider_id: ProviderId,
    command: &UsageCommand,
    source_label_suffix: &str,
) -> anyhow::Result<(ProviderFetchResult, Option<StatusInfo>)> {
    let provider = instantiate_provider(provider_id);
    let status_future = command
        .fetch_status
        .then(|| fetch_provider_status(provider_id));
    let mut ctx = command.ctx.clone();
    let settings = Settings::load();
    let account_projected = apply_stored_credentials(
        provider_id,
        command.account.as_deref(),
        &settings,
        &mut ctx,
        None,
    )?;
    if !account_projected
        && command.account.is_none()
        && (!command.all_accounts || manual_cookie_pinned(provider_id, &settings))
    {
        let cookies = std::cell::LazyCell::new(ManualCookies::load);
        populate_saved_cookie(provider_id, &settings, || &cookies, &mut ctx);
    }
    let mut result = within_deadline(command.deadline, provider.fetch_usage(&ctx)).await?;
    result.source_label.push_str(source_label_suffix);
    let status = if let Some(fut) = status_future {
        fut.await
    } else {
        None
    };
    Ok((result, status))
}

/// The token account and stored key a provider's fetch runs with. `usage` and
/// `serve` `/usage` both call this, so a login saved by `config login` (Copilot)
/// or an API key reaches the provider on either path. Returns whether a token
/// account was projected into the context.
pub(crate) fn apply_stored_credentials(
    provider_id: ProviderId,
    account_ref: Option<&str>,
    settings: &Settings,
    ctx: &mut FetchContext,
    service_cookies: Option<&LazyLock<ManualCookies>>,
) -> anyhow::Result<bool> {
    let account_projected = matches!(
        provider_id,
        ProviderId::Kimi | ProviderId::Doubao | ProviderId::OpenCodeGo
    ) && project_cli_account(provider_id, account_ref, ctx)?;
    populate_api_region_from_settings(provider_id, settings, ctx);
    if !account_projected && ctx.api_key.is_none() {
        ctx.api_key = resolve_cli_api_key(provider_id, account_ref)?;
    }
    let selected =
        apply_credential_source(provider_id, account_ref, settings, ctx, service_cookies)?;
    Ok(account_projected || selected)
}

/// Single-provider checks, serve /usage and ordinary dashboard rows must agree
/// with the all-accounts plan. Never use a provider key for a labeled session.
pub(crate) fn apply_credential_source(
    id: ProviderId,
    account_ref: Option<&str>,
    settings: &Settings,
    ctx: &mut FetchContext,
    service_cookies: Option<&LazyLock<ManualCookies>>,
) -> anyhow::Result<bool> {
    // A named session must still resolve to that account after the key is cleared.
    if !instantiate_provider(id).routes_saved_api_key() {
        apply_cookie_off(id, settings, ctx);
        return Ok(false);
    }
    // Unreadable settings carry first-run defaults, not a choice of account.
    if settings.load_state.is_unreadable_file() {
        ctx.api_key = None;
        ctx.manual_cookie_missing = true;
        anyhow::bail!("settings unavailable");
    }
    if ctx.source_mode == SourceMode::Auto {
        ctx.source_mode = if account_ref.is_some() {
            SourceMode::Web
        } else {
            SourceMode::parse(settings.usage_source(id)).unwrap_or_default()
        };
    }
    ctx.manual_cookie_missing |= settings.cookie_source(id) == "off";
    if (account_ref.is_some()
        || (settings.cookie_source(id) == "manual" && ctx.source_mode != SourceMode::OAuth))
        && project_cli_account(id, account_ref, ctx).inspect_err(|_| {
            // Serve continues with this context after an account error.
            ctx.api_key = None;
            ctx.manual_cookie_missing = true;
        })?
    {
        return Ok(true);
    }
    if ctx.source_mode == SourceMode::Web {
        ctx.api_key = None;
    }
    if ctx.api_key.is_none()
        && let Some(cookies) = service_cookies
    {
        populate_saved_cookie(id, settings, || cookies, ctx);
    }
    Ok(false)
}

pub(super) fn populate_saved_cookie<'a>(
    provider: ProviderId,
    settings: &Settings,
    load_cookies: impl FnOnce() -> &'a ManualCookies,
    ctx: &mut crate::core::FetchContext,
) {
    if settings.cookie_source(provider) != "manual"
        || (ctx.api_key.is_some() && instantiate_provider(provider).routes_saved_api_key())
        || !matches!(
            ctx.source_mode,
            crate::core::SourceMode::Auto | crate::core::SourceMode::Web
        )
        || ctx.manual_cookie_header.is_some()
        || ctx.manual_cookie_missing
        || ctx.token_account_isolated
    {
        return;
    }
    ctx.manual_cookie_header = load_cookies()
        .get(provider.cli_name())
        .filter(|cookie| !cookie.trim().is_empty())
        .map(str::to_owned);
    // The legacy default also reports "manual". Only an explicit selection
    // forbids discovering a different browser session when the store is empty.
    ctx.manual_cookie_missing =
        ctx.manual_cookie_header.is_none() && manual_cookie_pinned(provider, settings);
}

fn manual_cookie_pinned(provider: ProviderId, settings: &Settings) -> bool {
    settings
        .provider_config(provider)
        .and_then(|c| c.cookie_source.as_deref())
        == Some("manual")
        && instantiate_provider(provider).routes_saved_api_key()
}

/// Apply the selected labeled account to the same route used by the desktop
/// shell. The three v0.65 account-source ports require provider-specific route
/// selection in addition to the shared credential injection.
fn project_cli_account(
    provider: ProviderId,
    account_ref: Option<&str>,
    ctx: &mut crate::core::FetchContext,
) -> anyhow::Result<bool> {
    let store = TokenAccountStore::new();
    let data = match store.load_provider(provider) {
        Ok(data) => data,
        Err(_)
            if account_ref.is_some()
                || ctx.api_key.is_some()
                || instantiate_provider(provider).routes_saved_api_key() =>
        {
            anyhow::bail!("token accounts unavailable");
        }
        Err(_) => return Ok(false),
    };
    if data.accounts.is_empty() {
        if account_ref.is_some() {
            anyhow::bail!(
                "No token accounts configured for {}",
                provider.display_name()
            );
        }
        return Ok(false);
    }
    let account = if let Some(account_ref) = account_ref {
        find_token_account(&data, account_ref)?
    } else {
        data.active_account().ok_or_else(|| {
            anyhow::anyhow!("No active token account for {}", provider.display_name())
        })?
    }
    .clone();
    project_token_account(provider, &account, ctx);
    Ok(true)
}

pub(super) fn project_token_account(
    provider: ProviderId,
    account: &crate::core::TokenAccount,
    ctx: &mut crate::core::FetchContext,
) {
    let projected = TokenAccountOverride::from_account(provider, account.clone());
    let effective_source_mode = projected.effective_source_mode(ctx.source_mode);
    ctx.token_account_kind = Some(projected.kind);
    ctx.token_account_isolated = true;
    ctx.api_key = projected
        .env_override
        .as_ref()
        .and_then(|env| env.values().next().cloned());
    ctx.manual_cookie_header = projected.cookie_header;
    ctx.auto_prefer_web = projected.kind == TokenAccountKind::Cookie;

    if let Some(source_mode) = effective_source_mode {
        ctx.source_mode = source_mode;
    }
}

/// Resolve an API key from token accounts (active or `--account`) then stored keys.
///
/// Token-account env injection takes precedence over `api_keys.json` so multi-key
/// providers (OpenRouter, z.ai, ...) honor the selected labeled account.
fn resolve_cli_api_key(
    provider_id: ProviderId,
    account_ref: Option<&str>,
) -> anyhow::Result<Option<String>> {
    if TokenAccountSupport::is_supported(provider_id)
        && let Ok(data) = TokenAccountStore::new().load_provider(provider_id)
        && !data.accounts.is_empty()
    {
        let account = if let Some(account_ref) = account_ref {
            find_token_account(&data, account_ref)?
        } else {
            data.active_account().ok_or_else(|| {
                anyhow::anyhow!("No active token account for {}", provider_id.display_name())
            })?
        };
        if let Some(env) = TokenAccountSupport::env_override(provider_id, &account.token)
            && let Some(key) = env.into_values().next()
        {
            return Ok(Some(key));
        }
    }

    Ok(ApiKeys::load()
        .get(provider_id.cli_name())
        .map(|s| s.to_string()))
}

pub(super) fn find_token_account<'a>(
    data: &'a crate::core::ProviderAccountData,
    account_ref: &str,
) -> anyhow::Result<&'a crate::core::TokenAccount> {
    if let Ok(idx) = account_ref.parse::<usize>()
        && idx > 0
        && idx <= data.accounts.len()
    {
        return Ok(&data.accounts[idx - 1]);
    }
    if let Some(account) = data
        .accounts
        .iter()
        .find(|a| a.label.eq_ignore_ascii_case(account_ref))
    {
        return Ok(account);
    }
    anyhow::bail!(
        "Account '{}' not found. Use 'codexbar account list <provider>' to see accounts.",
        account_ref
    )
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    use crate::cli::usage::parallel::fetch_in_selection_order;

    /// Times at 1/50. Five providers, three slots: the first two never answer,
    /// the last one answers 31 s after the command started.
    #[tokio::test]
    async fn usage_deadline_leaves_the_other_providers_answered() {
        let started = Instant::now();
        let deadline = started + COMMAND_DEADLINE / 50;
        let slow = started + Duration::from_secs(31) / 50;
        let rows = fetch_in_selection_order(&[0, 1, 2, 3, 4], |provider| async move {
            within_deadline(Some(deadline), async move {
                match provider {
                    0 | 1 => std::future::pending::<()>().await,
                    4 => tokio::time::sleep_until(slow).await,
                    _ => tokio::time::sleep(Duration::from_millis(5)).await,
                }
                Ok(provider)
            })
            .await
        })
        .await;

        assert!(matches!(rows[0], Err(ProviderError::Timeout)));
        assert!(matches!(rows[1], Err(ProviderError::Timeout)));
        assert!(matches!(rows[2], Ok(2)));
        assert!(matches!(rows[3], Ok(3)));
        assert!(matches!(rows[4], Ok(4)));
        assert!(Instant::now() < deadline + Duration::from_millis(100));
    }

    #[tokio::test]
    async fn usage_deadline_none_lets_a_slow_provider_answer() {
        let slow = || async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(1)
        };
        let passed = Instant::now() + Duration::from_millis(10);
        assert!(matches!(within_deadline(None, slow()).await, Ok(1)));
        assert!(matches!(
            within_deadline(Some(passed), slow()).await,
            Err(ProviderError::Timeout)
        ));
    }
}
