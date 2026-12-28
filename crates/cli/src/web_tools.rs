//! Session-scoped state for the optional web built-ins
//! (`docs/design/web-tools-v0.md`): validated user settings, the
//! session seen-URL set (direct user messages read from the journal
//! plus structured `web_search` result URLs), and the configured search
//! provider. No socket is opened until a tool call reaches its own
//! guarded client.

use crate::ssrf::SeenUrls;
use crate::web_search::SearchProvider;
use config::WebSettings;
use std::path::{Path, PathBuf};

/// Per-executor web state. Rebuilt on every loop open from the user
/// settings and the session journal; structured `web_search` results
/// recorded in this process are kept in `seen`, and direct user
/// messages are re-read from the journal when a fetch needs them.
#[derive(Debug)]
pub(crate) struct WebToolState {
    pub(crate) settings: WebSettings,
    pub(crate) seen: SeenUrls,
    root: PathBuf,
    session: corelib::SessionId,
    pub(crate) provider: Box<dyn SearchProvider>,
}

impl WebToolState {
    pub(crate) fn new(root: &Path, session: &corelib::SessionId, settings: WebSettings) -> Self {
        let provider = crate::web_search::provider_from_settings(&settings);
        Self {
            settings,
            seen: SeenUrls::default(),
            root: root.to_path_buf(),
            session: session.clone(),
            provider,
        }
    }

    /// The seen-URL set at fetch time. Under `web.url_policy = any` no
    /// journal read happens; under `seen-only` the session's direct
    /// user messages are merged with the stored search result URLs.
    pub(crate) fn seen_for_fetch(&self) -> SeenUrls {
        let mut seen = self.seen.clone();
        if matches!(self.settings.url_policy, config::WebUrlPolicy::SeenOnly) {
            let conversation = crate::history::Conversation::read(&self.root, &self.session);
            let bound = conversation.bounded(usize::MAX);
            seen.record_messages(&bound.messages);
        }
        seen
    }
}

/// Builds the inert state used by test executor fixtures.
#[cfg(test)]
pub(crate) fn inert_for_tests(root: &Path) -> WebToolState {
    let session = corelib::SessionId::new("chat").expect("static test session id");
    WebToolState::new(root, &session, WebSettings::default())
}
