use super::*;
use crate::core::{Provider, TokenAccountKind};
use serde_json::json;

#[test]
fn api_and_vibe_keep_independent_percentages_and_reset_dates() {
    let result = parse(br#"{
        "api_budget":{"initial_budget":30,"currency":"EUR","usage_percentage":0,"reset_at":"2027-01-01T00:00:00Z"},
        "vibe_budget":{"initial_budget":300,"currency":"EUR","usage_percentage":45.5,"reset_at":"2027-01-04T00:00:00Z"}
    }"#).unwrap();
    assert_eq!(result.source_label, "api");
    assert!(result.cost.is_none());
    let usage = result.usage;
    assert_eq!(usage.primary_label.as_deref(), Some("Included API"));
    assert!(usage.primary.usage_known() && !usage.primary.is_informational);
    assert_eq!(usage.primary.used_percent, 0.0);
    assert_eq!(
        usage.primary.resets_at.unwrap().to_rfc3339(),
        "2027-01-01T00:00:00+00:00"
    );
    assert!(usage.primary.window_minutes.is_none());
    assert_eq!(usage.extra_rate_windows.len(), 1);
    let vibe = &usage.extra_rate_windows[0];
    assert_eq!(vibe.id, "mistral-monthly-plan");
    assert_eq!(vibe.window.used_percent, 45.5);
    assert_eq!(
        vibe.window.resets_at.unwrap().to_rfc3339(),
        "2027-01-04T00:00:00+00:00"
    );
}

#[test]
fn vibe_alone_is_measured_even_at_zero_and_a_bad_sibling_is_ignored() {
    let good = json!({"initial_budget":12,"currency":"EUR","usage_percentage":0,"reset_at":"bad"});
    for bad in [
        json!(null),
        json!({}),
        json!({"initial_budget":12,"currency":"EUR"}),
        json!({"initial_budget":0,"currency":"EUR","usage_percentage":0}),
        json!({"initial_budget":12,"currency":" ","usage_percentage":0}),
        json!({"initial_budget":12,"currency":"EUR","usage_percentage":-1}),
        json!({"initial_budget":12,"currency":"EUR","usage_percentage":101}),
        json!({"initial_budget":"12","currency":"EUR","usage_percentage":"0"}),
    ] {
        let response = |api, vibe| {
            parse(
                json!({"api_budget":api,"vibe_budget":vibe})
                    .to_string()
                    .as_bytes(),
            )
        };
        let usage = response(&bad, &good).unwrap().usage;
        assert!(usage.primary.is_informational && !usage.primary.usage_known());
        assert_eq!(usage.extra_rate_windows.len(), 1);
        let window = &usage.extra_rate_windows[0].window;
        assert!(window.usage_known() && !window.is_informational);
        assert_eq!(window.used_percent, 0.0);
        assert!(window.resets_at.is_none());
        let api = response(&good, &bad).unwrap().usage;
        assert!(api.primary.usage_known() && api.extra_rate_windows.is_empty());
        assert!(matches!(response(&bad, &bad), Err(ProviderError::Parse(_))));
    }
    for raw in ["{}", "null", "broken-private-body"] {
        let err = parse(raw.as_bytes()).unwrap_err();
        assert!(!err.to_string().contains(raw));
    }
}

#[test]
fn only_the_saved_key_goes_to_the_fixed_budget_endpoint() {
    let mut ctx = FetchContext {
        api_key: Some(" synthetic ".into()),
        manual_cookie_header: Some("session=fixture".into()),
        ..Default::default()
    };
    assert!(use_api(&ctx));
    let req = request(&ctx).unwrap().build().unwrap();
    assert_eq!(
        req.url().as_str(),
        "https://api.mistral.ai/v1/billing/budget"
    );
    assert_eq!(req.method(), reqwest::Method::GET);
    assert!(req.headers()["x-api-key"].is_sensitive());
    assert!(req.headers()["x-api-key"] == "synthetic");
    assert!(!req.headers().contains_key("cookie"));
    assert!(!req.headers().contains_key("authorization"));
    assert!(!format!("{req:?}").contains("synthetic"));
    ctx.source_mode = SourceMode::Web;
    assert!(!use_api(&ctx));
    ctx.source_mode = SourceMode::OAuth;
    assert!(use_api(&ctx));
    ctx.source_mode = SourceMode::Auto;
    ctx.token_account_isolated = true;
    ctx.token_account_kind = Some(TokenAccountKind::Cookie);
    assert!(!use_api(&ctx));
    ctx.source_mode = SourceMode::OAuth;
    assert!(matches!(request(&ctx), Err(ProviderError::AuthRequired)));
    assert!(!use_api(&FetchContext::default()));
}

#[tokio::test]
async fn bad_keys_do_not_fall_back_to_web() {
    for key in ["", " ", "bad key", "a\r\nb", "é"] {
        let ctx = FetchContext {
            api_key: Some(key.into()),
            ..Default::default()
        };
        assert!(matches!(
            MistralProvider::new().fetch_usage(&ctx).await,
            Err(ProviderError::AuthRequired)
        ));
    }
}

#[tokio::test]
async fn rejected_redirected_limited_and_stalled_requests_are_errors() {
    check_status(StatusCode::OK).unwrap();
    assert!(matches!(
        check_status(StatusCode::UNAUTHORIZED),
        Err(ProviderError::AuthRequired)
    ));
    let denied = check_status(StatusCode::FORBIDDEN).unwrap_err();
    assert_eq!(
        denied.to_string(),
        "Mistral budget HTTP 403. Check organization access, assigned seat and active billing month."
    );
    for code in [204, 302, 429, 500] {
        let error = check_status(StatusCode::from_u16(code).unwrap()).unwrap_err();
        assert!(matches!(error, ProviderError::Other(text) if text.ends_with(&code.to_string())));
    }
    let stalled = read_budget(Duration::ZERO, std::future::pending()).await;
    assert!(matches!(stalled, Err(ProviderError::Timeout)));
}
