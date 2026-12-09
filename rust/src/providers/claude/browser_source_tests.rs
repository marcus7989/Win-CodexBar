//! Claude reads a browser only under the automatic cookie source: `usage`,
//! `diagnose` and every serve row reach the browser through one place.

use super::{browser_cookies_selected, browser_sessions};
use crate::browser::detection::BrowserType;
use crate::browser::session_scan::test_support::FakeCookieStore;
use crate::core::{ProviderError, ProviderId};
use crate::settings::Settings;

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
