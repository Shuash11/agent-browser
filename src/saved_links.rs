//! User-saved account links (label + URL) persisted outside the install dir.
//!
//! Design rules (user-approved):
//! - Label + URL only. There is no field for passwords, cookies, or any
//!   credential anywhere in this feature.
//! - The GUI (Settings tab) writes; the agent only reads through the
//!   read-only `browser_saved_links` MCP tool.
//! - A missing or malformed file yields an empty list, never an error, so a
//!   corrupted file can never break the GUI or the agent.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Caps so a corrupted or hostile file cannot balloon memory or MCP output.
const MAX_LINKS: usize = 100;
const MAX_LABEL_CHARS: usize = 60;
const MAX_URL_CHARS: usize = 2048;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedLink {
    pub label: String,
    pub url: String,
}

/// Where the store lives. `%USERPROFILE%\Agent Browser\saved-links.json` by
/// default — beside the shared folder, never inside the install directory, so
/// an app update cannot overwrite it. Override with AGENT_BROWSER_SAVED_LINKS.
pub fn saved_links_path() -> PathBuf {
    if let Ok(path) = std::env::var("AGENT_BROWSER_SAVED_LINKS") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join("Agent Browser").join("saved-links.json")
}

/// Read saved links, skipping invalid entries. Missing or malformed files
/// return an empty list.
pub fn load(path: &Path) -> Vec<SavedLink> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return Vec::new(),
    };
    let parsed: serde_json::Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };
    // Accept both a bare array and { "links": [...] } for forward tolerance.
    let items = match &parsed {
        serde_json::Value::Array(items) => items.clone(),
        serde_json::Value::Object(map) => map
            .get("links")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let links: Vec<SavedLink> = items
        .into_iter()
        .filter_map(|item| serde_json::from_value::<SavedLink>(item).ok())
        .collect();
    sanitize(&links)
}

/// Validate, normalize, dedupe (case-insensitive label, last wins), and cap.
pub fn sanitize(links: &[SavedLink]) -> Vec<SavedLink> {
    let mut out: Vec<SavedLink> = Vec::new();
    for link in links {
        let label = link.label.trim().to_string();
        if label.is_empty() || label.chars().count() > MAX_LABEL_CHARS {
            continue;
        }
        let url = match normalize_url(&link.url) {
            Some(url) => url,
            None => continue,
        };
        // Replace any earlier entry with the same label (case-insensitive).
        if let Some(existing) = out.iter_mut().find(|l| l.label.eq_ignore_ascii_case(&label)) {
            existing.url = url;
            continue;
        }
        out.push(SavedLink { label, url });
    }
    if out.len() > MAX_LINKS {
        out.truncate(MAX_LINKS);
    }
    out
}

/// Persist links atomically (temp file + rename) and return the sanitized
/// list actually stored.
pub fn save(path: &Path, links: &[SavedLink]) -> Result<Vec<SavedLink>, String> {
    let clean = sanitize(links);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot create folder: {e}"))?;
    }
    let json = match serde_json::to_string_pretty(&clean) {
        Ok(json) => json,
        Err(e) => return Err(format!("cannot serialize: {e}")),
    };
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("cannot write temp file: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("cannot replace file: {e}"))?;
    Ok(clean)
}

/// Normalize a user-pasted link. Bare hosts get `https://` (same rule as the
/// address bar; a trailing `:port` is kept). Only http(s) is accepted, so
/// scheme-like input such as `javascript:alert(1)` is rejected, not wrapped.
fn normalize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_URL_CHARS {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else if let Some(colon) = trimmed.find(':') {
        let rest = &trimmed[colon + 1..];
        let is_port = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
        if !is_port {
            // e.g. `javascript:`, `data:`, `mailto:` — not a saved-link URL.
            return None;
        }
        format!("https://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&candidate).ok()?;
    if parsed.scheme() == "http" || parsed.scheme() == "https" {
        Some(candidate)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ab-saved-links-test-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir.join("saved-links.json")
    }

    #[test]
    fn round_trip_save_and_load() {
        let path = temp_path("roundtrip");
        let links = vec![
            SavedLink { label: "Facebook".into(), url: "https://facebook.com/me".into() },
            SavedLink { label: "My Repo".into(), url: "github.com/me/project".into() },
        ];
        let stored = save(&path, &links).expect("save should succeed");
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[1].url, "https://github.com/me/project");
        let loaded = load(&path);
        assert_eq!(loaded, stored);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn utf8_bom_is_tolerated() {
        let path = temp_path("bom");
        fs::write(&path, "\u{feff}[{\"label\":\"Facebook\",\"url\":\"https://facebook.com\"}]").unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].label, "Facebook");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn malformed_file_returns_empty() {
        let path = temp_path("malformed");
        fs::write(&path, "{not json at all").unwrap();
        assert!(load(&path).is_empty());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_file_returns_empty() {
        let path = temp_path("missing");
        let _ = fs::remove_file(&path);
        assert!(load(&path).is_empty());
    }

    #[test]
    fn invalid_entries_are_skipped_on_load() {
        let path = temp_path("skip");
        fs::write(
            &path,
            r#"[{"label":"Good","url":"https://a.com"},
                {"label":"","url":"https://b.com"},
                {"label":"NoScheme","url":"ftp://c.com"},
                {"url":"https://d.com"}]"#,
        )
        .unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].label, "Good");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn duplicate_labels_keep_last_case_insensitive() {
        let links = vec![
            SavedLink { label: "facebook".into(), url: "https://old.com".into() },
            SavedLink { label: "Facebook".into(), url: "https://new.com".into() },
        ];
        let clean = sanitize(&links);
        assert_eq!(clean.len(), 1);
        assert_eq!(clean[0].url, "https://new.com");
    }

    #[test]
    fn sanitize_enforces_cap() {
        let links: Vec<SavedLink> = (0..150)
            .map(|i| SavedLink { label: format!("Link {i}"), url: format!("https://x{i}.com") })
            .collect();
        assert_eq!(sanitize(&links).len(), MAX_LINKS);
    }

    #[test]
    fn bare_host_gets_https_and_junk_is_rejected() {
        assert_eq!(
            normalize_url("github.com/me"),
            Some("https://github.com/me".to_string())
        );
        assert_eq!(normalize_url("javascript:alert(1)"), None);
        assert_eq!(normalize_url("   "), None);
    }

    #[test]
    fn object_wrapped_file_is_tolerated() {
        let path = temp_path("wrapped");
        fs::write(&path, r#"{"links":[{"label":"A","url":"https://a.com"}]}"#).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].label, "A");
        let _ = fs::remove_file(&path);
    }
}
