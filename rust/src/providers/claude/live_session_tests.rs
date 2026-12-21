//! Which claude.ai session the web path uses: the one the browser holds now,
//! not the saved header of an account or organization the user left
//! (VibeTV-shop/vibetv#697).

use super::ClaudeWebApiFetcher;
use crate::core::ProviderError;
use crate::providers::test_support::{mock_response, mock_response_expect};
use mockito::Server;
use std::cell::{Cell, RefCell};

const LIVE: &str = "sessionKey=sk-live; lastActiveOrg=org-team";
const SAVED: &str = "sessionKey=sk-saved; lastActiveOrg=org-personal";
const USAGE_BODY: &str = r#"{"five_hour": {"utilization": 11}}"#;

struct Outcome {
    result: Result<(), ProviderError>,
    stored: Option<String>,
    cleared: bool,
}

async fn run(
    server: &Server,
    live: Vec<String>,
    saved: Option<&str>,
    no_session: ProviderError,
) -> Outcome {
    let fetcher = ClaudeWebApiFetcher::new().with_base_url(server.url());
    let stored = RefCell::new(None);
    let cleared = Cell::new(false);
    let result = fetcher
        .fetch_live_session_first(
            &mut live.into_iter(),
            saved.map(str::to_string),
            |header| *stored.borrow_mut() = Some(header.to_string()),
            || cleared.set(true),
            |_| no_session,
        )
        .await
        .map(|_| ());
    Outcome {
        result,
        stored: stored.into_inner(),
        cleared: cleared.get(),
    }
}

#[tokio::test]
async fn live_browser_session_wins_over_the_saved_one() {
    let mut server = Server::new_async().await;
    let team = mock_response_expect(
        &mut server,
        "GET",
        "/organizations/org-team/usage",
        200,
        USAGE_BODY,
        1,
    )
    .await;
    let personal = mock_response_expect(
        &mut server,
        "GET",
        "/organizations/org-personal/usage",
        200,
        USAGE_BODY,
        0,
    )
    .await;

    let got = run(
        &server,
        vec![LIVE.into()],
        Some(SAVED),
        ProviderError::NoCookies,
    )
    .await;

    assert!(got.result.is_ok());
    assert_eq!(got.stored.as_deref(), Some(LIVE));
    team.assert_async().await;
    personal.assert_async().await;
}

#[tokio::test]
async fn saved_session_is_the_fallback_when_no_browser_session_is_readable() {
    let mut server = Server::new_async().await;
    let personal = mock_response_expect(
        &mut server,
        "GET",
        "/organizations/org-personal/usage",
        200,
        USAGE_BODY,
        1,
    )
    .await;

    let got = run(&server, vec![], Some(SAVED), ProviderError::NoCookies).await;

    assert!(got.result.is_ok());
    assert_eq!(got.stored, None);
    personal.assert_async().await;
}

#[tokio::test]
async fn rejected_saved_fallback_is_cleared() {
    let mut server = Server::new_async().await;
    mock_response(
        &mut server,
        "GET",
        "/organizations/org-personal/usage",
        401,
        "{}",
    )
    .await;

    let got = run(&server, vec![], Some(SAVED), ProviderError::NoCookies).await;

    assert!(matches!(
        got.result,
        Err(ProviderError::AuthRejected { .. })
    ));
    assert!(got.cleared);
}

#[tokio::test]
async fn nothing_to_read_and_nothing_saved_reports_why_no_session_exists() {
    let server = Server::new_async().await;

    let got = run(&server, vec![], None, ProviderError::NoCookies).await;

    assert!(matches!(got.result, Err(ProviderError::NoCookies)));
}

#[tokio::test]
async fn signed_out_browser_is_not_replaced_by_the_saved_session() {
    let mut server = Server::new_async().await;
    mock_response(
        &mut server,
        "GET",
        "/organizations/org-team/usage",
        401,
        "{}",
    )
    .await;
    let personal = mock_response_expect(
        &mut server,
        "GET",
        "/organizations/org-personal/usage",
        200,
        USAGE_BODY,
        0,
    )
    .await;

    let got = run(
        &server,
        vec![LIVE.into()],
        Some(SAVED),
        ProviderError::NoCookies,
    )
    .await;

    assert!(matches!(
        got.result,
        Err(ProviderError::AuthRejected { .. })
    ));
    personal.assert_async().await;
}

/// An added account whose cookie claude.ai rejects shows that error, not the
/// numbers of the Claude Code login of this computer (a token in the context
/// stands for that login, as in `claude_code_answers_first`).
#[tokio::test]
async fn rejected_cookie_of_an_added_account_never_falls_back_to_the_computer_login() {
    use crate::core::Provider;
    use crate::core::{FetchContext, SourceMode};

    let mut server = Server::new_async().await;
    let rejected = mock_response_expect(&mut server, "GET", "/organizations", 401, "", 1).await;
    let mut provider = super::super::ClaudeProvider::new();
    provider.web_fetcher = ClaudeWebApiFetcher::new().with_base_url(server.url());
    let ctx = FetchContext {
        source_mode: SourceMode::Auto,
        manual_cookie_header: Some("sessionKey=sk-rejected".to_string()),
        api_key: Some("claude-code-login-token".to_string()),
        token_account_isolated: true,
        ..FetchContext::default()
    };

    let result = provider.fetch_usage(&ctx).await;

    assert!(
        matches!(&result, Err(error) if error.to_string() == "Authentication required (organizations: HTTP 401)"),
        "{result:?}"
    );
    rejected.assert_async().await;
}

/// A Cloudflare challenge on an added account is reported without OAuth or
/// sign-in wording, which VibeTV reads as "Sign in again".
#[tokio::test]
async fn cloudflare_challenge_of_an_added_account_has_no_sign_in_wording() {
    use crate::core::{FetchContext, Provider, SourceMode};

    let mut server = Server::new_async().await;
    let blocked = server
        .mock("GET", "/organizations")
        .with_status(403)
        .with_body("<title>Just a moment...</title>")
        .expect(1)
        .create_async()
        .await;
    let mut provider = super::super::ClaudeProvider::new();
    provider.web_fetcher = ClaudeWebApiFetcher::new().with_base_url(server.url());
    let ctx = FetchContext {
        source_mode: SourceMode::Auto,
        manual_cookie_header: Some("sessionKey=sk-x".to_string()),
        token_account_isolated: true,
        ..FetchContext::default()
    };

    let message = provider.fetch_usage(&ctx).await.unwrap_err().to_string();

    let lower = message.to_ascii_lowercase();
    assert!(lower.contains("cloudflare"), "{message}");
    for word in [
        "oauth",
        "sign in",
        "sign-in",
        "login",
        "authenticat",
        "session",
        "cookie",
        "credential",
    ] {
        assert!(!lower.contains(word), "{word}: {message}");
    }
    blocked.assert_async().await;
}
