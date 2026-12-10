//! Claude reads a browser only under the automatic cookie source: `usage`,
//! `diagnose` and every serve row reach the browser through one place.

use super::{
    ClaudeWebApiFetcher, browser_cookies_selected, browser_sessions, saved_browser_header,
};
use crate::browser::detection::BrowserType;
use crate::browser::session_scan::test_support::FakeCookieStore;
use crate::core::{ProviderError, ProviderId};
use crate::providers::test_support::mock_response_expect;
use crate::settings::Settings;
use mockito::Server;
use std::cell::Cell;

const SAVED: &str = "sessionKey=sk-saved; lastActiveOrg=org-personal";
const USAGE_BODY: &str = r#"{"five_hour": {"utilization": 11}}"#;

fn settings(cookie_source: &str) -> Settings {
    let mut settings = Settings::default();
    settings.set_cookie_source(ProviderId::Claude, cookie_source);
    settings
}

fn signed_in_chrome() -> FakeCookieStore {
    FakeCookieStore::default().cookies(BrowserType::Chrome, "claude.ai", &[("sessionKey", "sk")])
}

#[test]
fn only_the_automatic_cookie_source_selects_a_browser() {
    assert!(!browser_cookies_selected(&Settings::default()));
    for (source, selected) in [
        ("manual", false),
        ("off", false),
        ("auto", true),
        ("browser", true),
        ("web", true),
        ("AUTO", true),
    ] {
        assert_eq!(browser_cookies_selected(&settings(source)), selected);
    }
}

#[test]
fn the_default_and_off_never_read_a_browser() {
    let store = signed_in_chrome();
    for source in ["manual", "off"] {
        let mut sessions = browser_sessions(&settings(source), &store, &["claude.ai"]);
        assert_eq!(sessions.next(), None);
        assert!(matches!(
            sessions.exhaustion_error(),
            ProviderError::NoCookies
        ));
    }
    assert!(store.reads().is_empty());
}

#[test]
fn the_automatic_cookie_source_still_reads_the_browser() {
    let store = signed_in_chrome();
    let mut sessions = browser_sessions(&settings("auto"), &store, &["claude.ai"]);
    assert_eq!(sessions.next().as_deref(), Some("sessionKey=sk"));
    assert!(!store.reads().is_empty());
}

/// The saved header of an earlier browser import (#1271): `off` neither loads
/// nor sends it; `manual` still sends it, and still reads no browser.
async fn fetch_like_fetch_with_cookies(
    server: &Server,
    cookie_source: &str,
    store: &FakeCookieStore,
    loaded: &Cell<bool>,
) -> Result<(), ProviderError> {
    let settings = settings(cookie_source);
    let mut sessions = browser_sessions(&settings, store, &["claude.ai"]);
    let cached = saved_browser_header(&settings, || {
        loaded.set(true);
        Some(SAVED.to_string())
    });
    ClaudeWebApiFetcher::new()
        .with_base_url(server.url())
        .fetch_live_session_first(
            &mut sessions,
            cached,
            |_| {},
            || {},
            |sessions| sessions.exhaustion_error(),
        )
        .await
        .map(|_| ())
}

#[tokio::test]
async fn off_neither_loads_nor_sends_the_saved_browser_header() {
    let mut server = Server::new_async().await;
    let personal = mock_response_expect(
        &mut server,
        "GET",
        "/organizations/org-personal/usage",
        200,
        USAGE_BODY,
        0,
    )
    .await;
    let store = signed_in_chrome();
    let loaded = Cell::new(false);

    let got = fetch_like_fetch_with_cookies(&server, "off", &store, &loaded).await;

    assert!(matches!(got, Err(ProviderError::NoCookies)));
    assert!(!loaded.get());
    assert!(store.reads().is_empty());
    personal.assert_async().await;
}

#[tokio::test]
async fn manual_still_sends_the_saved_browser_header_and_reads_no_browser() {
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
    let store = signed_in_chrome();
    let loaded = Cell::new(false);

    let got = fetch_like_fetch_with_cookies(&server, "manual", &store, &loaded).await;

    assert!(got.is_ok());
    assert!(loaded.get());
    assert!(store.reads().is_empty());
    personal.assert_async().await;
}

#[tokio::test]
async fn nothing_saved_under_manual_reports_no_cookies() {
    let server = Server::new_async().await;
    let store = signed_in_chrome();
    let settings = settings("manual");
    let cached = saved_browser_header(&settings, || None);
    let mut sessions = browser_sessions(&settings, &store, &["claude.ai"]);

    let got = ClaudeWebApiFetcher::new()
        .with_base_url(server.url())
        .fetch_live_session_first(
            &mut sessions,
            cached,
            |_| {},
            || {},
            |s| s.exhaustion_error(),
        )
        .await;

    assert!(matches!(got, Err(ProviderError::NoCookies)));
    assert!(store.reads().is_empty());
}
