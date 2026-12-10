//! Manual update check against GitHub releases. No agent access, no background polling.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use semver::Version;
use sha2::{Digest, Sha256};

const RELEASES_API: &str =
    "https://api.github.com/repos/Shuash11/agent-browser/releases/latest";

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub notes: String,
    pub asset_name: String,
    pub download_url: String,
    pub sha256: Option<String>,
}

pub fn check_latest() -> Result<Option<ReleaseInfo>, String> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .build()
        .new_agent();
    let mut body = String::new();
    let mut last_error = String::new();
    for attempt in 0..3 {
        match agent
            .get(RELEASES_API)
            .header("User-Agent", "agent-browser-updater")
            .header("Accept", "application/vnd.github+json")
            .call()
        {
            Ok(response) => match response.into_body().read_to_string() {
                Ok(text) => { body = text; break; }
                Err(e) => last_error = format!("read release JSON failed: {e}"),
            },
            Err(e) => last_error = format!("update check failed: {e}"),
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(400 + attempt * 600));
        }
    }
    if body.is_empty() {
        return Err(last_error);
    }
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("invalid release JSON: {e}"))?;

    let tag = json.get("tag_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let version = tag.strip_prefix('v').unwrap_or(&tag).to_string();
    let latest = Version::parse(&version).map_err(|e| format!("bad release version: {e}"))?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("bad current version: {e}"))?;
    if latest <= current {
        return Ok(None);
    }

    let mut asset_name = String::new();
    let mut download_url = String::new();
    let mut sha256 = None;
    if let Some(assets) = json.get("assets").and_then(|a| a.as_array()) {
        for asset in assets {
            let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.ends_with(".exe") && name.contains("Setup") {
                asset_name = name.to_string();
                download_url = asset
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                sha256 = asset
                    .get("digest")
                    .and_then(|v| v.as_str())
                    .map(|d| d.strip_prefix("sha256:").unwrap_or(d).to_string());
                break;
            }
        }
    }
    if download_url.is_empty() {
        return Err("release has no installer asset".to_string());
    }

    Ok(Some(ReleaseInfo {
        tag,
        version,
        notes: json.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        asset_name,
        download_url,
        sha256,
    }))
}

pub fn download_verified(info: &ReleaseInfo, path: &Path) -> Result<(), String> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build()
        .new_agent();
    let mut response = agent
        .get(&info.download_url)
        .header("User-Agent", "agent-browser-updater")
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let expected = info.sha256.as_deref().unwrap_or("");
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("release has no valid SHA-256 digest; refusing to verify update".into());
    }
    let temp = path.with_extension("download.part");
    let mut file = fs::File::create(&temp).map_err(|e| format!("create installer failed: {e}"))?;
    let mut reader = response.body_mut().as_reader();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            let _ = fs::remove_file(&temp);
            format!("download read failed: {e}")
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|e| {
            let _ = fs::remove_file(&temp);
            format!("download write failed: {e}")
        })?;
    }
    drop(file);
    let actual = hex(hasher.finalize().to_vec());
    if !actual.eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(&temp);
        return Err(format!("SHA-256 mismatch: {actual} != {expected}"));
    }
    fs::rename(&temp, path).map_err(|e| {
        let _ = fs::remove_file(&temp);
        format!("could not install verified download: {e}")
    })?;
    Ok(())
}

fn hex(bytes: Vec<u8>) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02X}"));
    }
    out
}

pub fn pending_dir(root: &Path) -> PathBuf {
    root.join("data").join("pending")
}

pub fn pending_asset_name(asset: &str) -> Result<String, String> {
    if asset.is_empty() || asset.contains('/') || asset.contains('\\') || asset.contains("..") {
        return Err("invalid installer asset name".into());
    }
    Ok(asset.to_string())
}

pub fn write_pending_marker(
    dir: &Path,
    version: &str,
    asset: &str,
    sha256: &str,
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create pending dir failed: {e}"))?;
    let marker = dir.join("pending-update.json");
    let tmp = dir.join("pending-update.json.tmp");
    let text = serde_json::json!({
        "version": version,
        "installer": asset,
        "sha256": sha256.to_ascii_lowercase(),
    })
    .to_string();
    fs::write(&tmp, text).map_err(|e| format!("write pending marker failed: {e}"))?;
    fs::rename(&tmp, &marker).map_err(|e| format!("finalize pending marker failed: {e}"))?;
    Ok(())
}

/// Download + verify the installer into <root>/data/pending and only then
/// write the marker the launcher acts on. Never touches the running app.
pub fn stage_pending(root: &Path, info: &ReleaseInfo) -> Result<PathBuf, String> {
    let asset = pending_asset_name(&info.asset_name)?;
    let dir = pending_dir(root);
    fs::create_dir_all(&dir).map_err(|e| format!("create pending dir failed: {e}"))?;
    let dest = dir.join(&asset);
    download_verified(info, &dest)?;
    write_pending_marker(&dir, &info.version, &asset, info.sha256.as_deref().unwrap_or(""))?;
    Ok(dest)
}

fn state_path(root: &Path) -> PathBuf {
    root.join("data").join("update-state.json")
}

pub fn is_skipped(root: &Path, tag: &str) -> bool {
    let Ok(text) = fs::read_to_string(state_path(root)) else { return false };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else { return false };
    json.get("skipped_tag").and_then(|v| v.as_str()) == Some(tag)
}

pub fn skip(root: &Path, tag: &str) {
    let path = state_path(root);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let text = serde_json::json!({ "skipped_tag": tag }).to_string();
    let _ = fs::write(path, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_marker_roundtrips_and_asset_names_are_leaf_only() {
        let dir = std::env::temp_dir().join("ab-updater-pending-test");
        let _ = fs::remove_dir_all(&dir);
        write_pending_marker(&dir, "9.9.9", "AgentBrowser-Setup-9.9.9.exe", "ABCDEF").unwrap();
        let text = fs::read_to_string(dir.join("pending-update.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["version"], "9.9.9");
        assert_eq!(v["installer"], "AgentBrowser-Setup-9.9.9.exe");
        assert_eq!(v["sha256"], "abcdef");
        assert!(pending_asset_name("../evil.exe").is_err());
        assert!(pending_asset_name("a/b.exe").is_err());
        assert!(pending_asset_name("").is_err());
        assert_eq!(pending_asset_name("ok.exe").unwrap(), "ok.exe");
        let _ = fs::remove_dir_all(&dir);
    }
}
