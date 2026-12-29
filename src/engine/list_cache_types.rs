//! How a render uses the display-list cache, and what came of it.

use serde::{Deserialize, Serialize};

/// Whether a render may use the display-list cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ListCacheMode {
    /// Use a stored list where nothing it depends on has changed, and store a new one otherwise.
    #[default]
    ReadWrite,
    /// Neither read nor write.
    Off,
}

/// What the display-list cache did for a render.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ListCacheStatus {
    /// Not asked, as for [`super::DesignEngine::render_direct`], sessions and a budget of the caller.
    #[default]
    Off,
    /// Drawn from a stored list.
    Hit,
    /// Recorded and written.
    Stored,
    /// An entry was stale or damaged; recorded again and written.
    Rebuilt,
    /// Drawn without the cache; a diagnostic says why.
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::RenderRequest;

    #[test]
    fn a_request_without_the_field_may_use_the_cache() {
        let stored =
            r#"{"overlay":null,"viewport":null,"scale":2.0,"max_edge":null,"background":null}"#;
        let request: RenderRequest = serde_json::from_str(stored).unwrap();
        assert_eq!(request.list_cache, ListCacheMode::ReadWrite);
        assert_eq!(
            RenderRequest::default().list_cache,
            ListCacheMode::ReadWrite
        );

        let off = RenderRequest {
            list_cache: ListCacheMode::Off,
            ..request
        };
        let text = serde_json::to_string(&off).unwrap();
        assert!(text.contains(r#""list_cache":"off""#), "{text}");
        assert_eq!(serde_json::from_str::<RenderRequest>(&text).unwrap(), off);
        let status = serde_json::to_string(&ListCacheStatus::Unavailable).unwrap();
        assert_eq!(status, r#""unavailable""#);
    }
}
