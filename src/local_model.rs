//! Local GGUF model hosting. A dropped model is served by the bundled
//! llama.cpp server over loopback only, so confidential work never leaves
//! the machine. OpenCode config is merged, not replaced, when switching.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

const PORT: u16 = 8080;
const MODEL_ID: &str = "local-model";
const LOCAL_PROVIDER_ID: &str = "agent-browser-local";
const LOCAL_MODEL: &str = "agent-browser-local/local-model";
const LEGACY_LOCAL_MODELS: [&str; 1] = ["local/local-model"];
const HEALTH_URL: &str = "http://127.0.0.1:8080/health";

/// Validate a candidate model file WITHOUT touching any running model:
/// must exist, carry a .gguf extension, be at least 8 bytes, and start
/// with the GGUF magic. Returns the file size in bytes. Callers must run
/// this before stopping a working model, so a bad path cannot kill it.
fn validate_gguf(path: &Path) -> Result<u64, String> {
    if !path.is_file() {
        return Err(format!("model file not found: {}", path.display()));
    }
    if path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase() != "gguf" {
        return Err("model file must be a .gguf".into());
    }
    let size = std::fs::metadata(path)
        .map_err(|e| format!("could not stat model file {}: {e}", path.display()))?
        .len();
    if size < 8 {
        return Err("model file is too small to be a GGUF".into());
    }
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map_err(|e| format!("could not read model file {}: {e}", path.display()))?;
    if &magic != b"GGUF" {
        return Err("model file is not a valid GGUF (bad magic)".into());
    }
    Ok(size)
}

fn strip_jsonc_comments(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            out.push_str("  ");
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                out.push(if chars[i] == '\r' { '\r' } else { ' ' });
                i += 1;
            }
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            out.push_str("  ");
            i += 2;
            while i < chars.len() {
                if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    out.push_str("  ");
                    i += 2;
                    break;
                }
                let ch = chars[i];
                out.push(if ch == '\n' || ch == '\r' { ch } else { ' ' });
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }

    let chars: Vec<char> = out.chars().collect();
    let mut normalized = String::with_capacity(out.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            normalized.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            normalized.push(c);
            i += 1;
            continue;
        }
        if c == ',' {
            let mut next = i + 1;
            while next < chars.len() && chars[next].is_whitespace() {
                next += 1;
            }
            if next < chars.len() && (chars[next] == '}' || chars[next] == ']') {
                i += 1;
                continue;
            }
        }
        normalized.push(c);
        i += 1;
    }
    normalized
}

fn parse_config(text: &str) -> Result<Value, String> {
    let json = strip_jsonc_comments(text);
    serde_json::from_str(&json).map_err(|_| "invalid OpenCode JSONC configuration".into())
}

fn discard_staged(staged: &[(String, PathBuf, PathBuf, Option<Vec<u8>>)]) {
    for (_, _, tmp, _) in staged {
        let _ = std::fs::remove_file(tmp);
    }
}

/// Rename every staged config into place. If any rename fails, attempt to
/// restore destinations already renamed to their original bytes (or remove
/// them when they did not exist before).
fn commit_config_renames(
    staged: &[(String, PathBuf, PathBuf, Option<Vec<u8>>)],
) -> Result<(), String> {
    let mut renamed: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    for (key, path, tmp, previous) in staged {
        if std::fs::rename(tmp, path).is_err() {
            let mut rollback_failed = false;
            for (restored_path, restored_previous) in &renamed {
                match restored_previous {
                    Some(bytes) => {
                        if std::fs::write(restored_path, bytes).is_err() {
                            rollback_failed = true;
                        }
                    }
                    None => {
                        if std::fs::remove_file(restored_path).is_err() {
                            rollback_failed = true;
                        }
                    }
                }
            }
            discard_staged(staged);
            return Err(if rollback_failed {
                format!(
                    "could not update OpenCode config {key}; config rollback was incomplete"
                )
            } else {
                format!(
                    "could not update OpenCode config {key}; earlier updates were rolled back"
                )
            });
        }
        renamed.push((path.clone(), previous.clone()));
    }
    Ok(())
}

fn write_config_updates(configs: Vec<(String, PathBuf, Value)>) -> Result<(), String> {
    let mut staged: Vec<(String, PathBuf, PathBuf, Option<Vec<u8>>)> = Vec::new();
    for (key, path, config) in configs {
        let text = serde_json::to_string_pretty(&config)
            .map_err(|_| format!("could not serialize OpenCode config {key}"))?;
        let tmp = path.with_extension("jsonc.tmp");
        if std::fs::write(&tmp, text).is_err() {
            let _ = std::fs::remove_file(&tmp);
            discard_staged(&staged);
            return Err(format!("could not stage OpenCode config {key}"));
        }
        let previous = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => {
                let _ = std::fs::remove_file(&tmp);
                discard_staged(&staged);
                return Err(format!("could not back up OpenCode config {key}"));
            }
        };
        staged.push((key, path, tmp, previous));
    }
    commit_config_renames(&staged)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelState {
    pub model_path: Option<String>,
    pub provider: String,
    /// App-config model overrides to restore when returning to the user's
    /// configured provider. `None` values represent a previously absent key.
    pub previous_models: Option<BTreeMap<String, Option<String>>>,
    /// Persisted only for compatibility; always written as false. Runtime
    /// status is derived from the owned child process.
    pub running: bool,
}

impl Default for ModelState {
    fn default() -> Self {
        Self {
            model_path: None,
            provider: "configured".into(),
            previous_models: None,
            running: false,
        }
    }
}

struct Inner {
    state: ModelState,
    child: Option<Child>,
}

pub struct LocalModel {
    root: PathBuf,
    inner: Mutex<Inner>,
    /// Serializes load/stop/switch operations across GUI and MCP callers.
    op: Mutex<()>,
}

impl Drop for LocalModel {
    fn drop(&mut self) {
        self.stop_locked();
    }
}

impl LocalModel {
    pub fn new(root: PathBuf) -> Self {
        let mut state = Self::read_state(&root);
        // A process from a previous session cannot still be ours.
        state.running = false;
        if state.provider == "cloud" {
            state.provider = "configured".into();
        }
        Self { root, inner: Mutex::new(Inner { state, child: None }), op: Mutex::new(()) }
    }

    fn state_path(root: &Path) -> PathBuf {
        root.join("local-model.json")
    }

    fn read_state(root: &Path) -> ModelState {
        let path = Self::state_path(root);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .unwrap_or_default(),
            Err(_) => ModelState::default(),
        }
    }

    /// Persist model state through a same-directory temp file and an atomic
    /// rename so an interrupted write can never corrupt the previous-model
    /// record that config restoration depends on.
    fn save_state(&self, state: &ModelState) -> Result<(), String> {
        let mut persisted = state.clone();
        persisted.running = false;
        let text = serde_json::to_string_pretty(&persisted)
            .map_err(|e| format!("could not serialize local-model state: {e}"))?;
        let path = Self::state_path(&self.root);
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)
            .map_err(|e| format!("could not stage local-model state: {e}"))?;
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("could not write local-model state {}", path.display()));
        }
        Ok(())
    }

    fn child_alive(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        match inner.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn healthy() -> bool {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .new_agent();
        agent.get(HEALTH_URL).call().is_ok()
    }

    pub fn status(&self) -> String {
        let state = self.state();
        let alive = self.child_alive() && Self::healthy();
        let mut value = serde_json::to_value(&state).unwrap_or_default();
        value["port"] = json!(PORT);
        value["model_id"] = json!(MODEL_ID);
        value["runtime_ready"] = json!(self.server_exe().is_file());
        value["running"] = json!(alive);
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
    }

    fn state(&self) -> ModelState {
        self.inner.lock().unwrap().state.clone()
    }

    fn server_exe(&self) -> PathBuf {
        self.root.join("models").join("llama").join("llama-server.exe")
    }

    fn ensure_runtime(&self) -> Result<PathBuf, String> {
        let exe = self.server_exe();
        if exe.is_file() {
            return Ok(exe);
        }
        let zip = self.root.join("runtime").join("llama-cpu.zip");
        if !zip.is_file() {
            return Err("bundled llama.cpp runtime is missing".into());
        }
        let expected_path = self.root.join("runtime").join("llama-cpu.sha256");
        let expected = std::fs::read_to_string(&expected_path)
            .map_err(|_| "bundled runtime checksum is missing".to_string())?;
        let expected = expected.trim().to_ascii_lowercase();
        use sha2::{Digest, Sha256};
        let bytes = std::fs::read(&zip).map_err(|e| format!("runtime read failed: {e}"))?;
        let actual = Sha256::digest(&bytes)
            .iter().map(|b| format!("{b:02x}")).collect::<String>();
        if actual != expected {
            return Err("bundled runtime SHA-256 mismatch; refusing to extract".into());
        }
        let dir = exe.parent().unwrap();
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let script = format!(
            "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
            zip.display(),
            dir.display()
        );
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() || !exe.is_file() {
            return Err("could not extract llama.cpp runtime".into());
        }
        Ok(exe)
    }

    /// Kill and wait outside the state lock so a stuck child cannot freeze
    /// the GUI event loop.
    fn stop_locked(&self) -> String {
        let child = {
            let mut inner = self.inner.lock().unwrap();
            inner.state.running = false;
            inner.child.take()
        };
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let state = self.state();
        match self.save_state(&state) {
            Ok(()) => "local model stopped".into(),
            Err(error) => format!("local model stopped, but state persistence failed: {error}"),
        }
    }

    pub fn stop(&self) -> String {
        let _guard = self.op.lock().unwrap();
        self.stop_locked()
    }

    pub fn load(&self, raw_path: &str) -> Result<String, String> {
        let _guard = self.op.lock().unwrap();
        let path = PathBuf::from(raw_path.trim().trim_matches('"'));
        // Validate fully before stopping anything: a bad file must leave a
        // currently running model untouched.
        let size_bytes = validate_gguf(&path)?;
        let _ = self.stop_locked();
        let exe = self.ensure_runtime()?;
        let mut child = Command::new(&exe)
            .args([
                "-m",
                &path.to_string_lossy(),
                "--host", "127.0.0.1",
                "--port", &PORT.to_string(),
                "-c", "4096",
                "-a", MODEL_ID,
                "--no-webui",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start llama-server: {e}"))?;
        let mut ready = false;
        for _ in 0..120 {
            std::thread::sleep(Duration::from_millis(500));
            if !matches!(child.try_wait(), Ok(None)) {
                let _ = self.stop_locked();
                return Err("llama-server exited during startup".into());
            }
            if Self::healthy() {
                ready = true;
                break;
            }
        }
        if !ready {
            {
                let mut inner = self.inner.lock().unwrap();
                inner.child = Some(child);
            }
            let _ = self.stop_locked();
            return Err("llama-server did not become healthy within 60 seconds".into());
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.child = Some(child);
            inner.state.model_path = Some(path.to_string_lossy().to_string());
        }
        let state = self.state();
        self.save_state(&state)?;
        let result = self.use_provider_inner("local")?;
        Ok(format!(
            "local model loaded: {} ({:.1} MiB) ({result})",
            path.file_name().unwrap_or_default().to_string_lossy(),
            size_bytes as f64 / (1024.0 * 1024.0)
        ))
    }

    /// Add the namespaced local provider and temporarily select it. Returning
    /// to `cloud` restores the exact app-level model overrides that were
    /// present before the local switch, or removes the app override so
    /// OpenCode can use the user's global/project provider selection.
    fn merge_config(&self, provider: &str) -> Result<(), String> {
        let paths = [
            ("opencode.jsonc", self.root.join("opencode.jsonc")),
            (".opencode/opencode.jsonc", self.root.join(".opencode").join("opencode.jsonc")),
        ];
        let mut configs = Vec::new();
        for (key, path) in paths {
            if !path.is_file() {
                continue;
            }
            let source = std::fs::read_to_string(&path)
                .map_err(|_| format!("could not read OpenCode config {}", path.display()))?;
            let config = parse_config(&source)?;
            if !config.is_object() {
                return Err(format!("OpenCode config {} must be an object", path.display()));
            }
            configs.push((key.to_string(), path, config));
        }
        if configs.is_empty() {
            return Err("no Agent Browser OpenCode config files were found".into());
        }

        if provider == "local" {
            let template_path = self.root.join("opencode.local.jsonc");
            let template_text = std::fs::read_to_string(&template_path)
                .map_err(|_| "local provider template is missing".to_string())?;
            let template = parse_config(&template_text)?;
            let local_provider = template
                .get("providers")
                .and_then(|p| p.get(LOCAL_PROVIDER_ID))
                .cloned()
                .ok_or_else(|| "namespaced local provider template is missing".to_string())?;

            let current_state = self.state();
            let mut previous = current_state.previous_models.clone().unwrap_or_else(|| {
                configs.iter().map(|(key, _, config)| {
                    let model = config.get("model").and_then(Value::as_str)
                        .filter(|model| {
                            *model != LOCAL_MODEL
                                && !(current_state.provider == "local"
                                    && LEGACY_LOCAL_MODELS.contains(model))
                        })
                        .map(str::to_string);
                    (key.clone(), model)
                }).collect()
            });

            let mut updates = Vec::new();
            for (key, path, mut config) in configs {
                let original = config.clone();
                let root = config.as_object_mut().unwrap();
                if let Some(existing) = root.get("model") {
                    if !existing.is_string() {
                        return Err(format!("model in {key} must be a provider/model string"));
                    }
                }
                let current_model = root.get("model").and_then(Value::as_str);
                let owned_local_override = current_model == Some(LOCAL_MODEL)
                    || (current_state.provider == "local"
                        && current_model.is_some_and(|model| LEGACY_LOCAL_MODELS.contains(&model)));
                if !owned_local_override {
                    previous.insert(key.clone(), current_model.map(str::to_string));
                }
                let providers = root.entry("providers").or_insert_with(|| json!({}));
                let providers = providers.as_object_mut()
                    .ok_or_else(|| format!("providers in {key} must be an object"))?;
                match providers.get(LOCAL_PROVIDER_ID) {
                    Some(existing) if existing != &local_provider => {
                        return Err(format!(
                            "provider id {LOCAL_PROVIDER_ID} is already used in {key}; leaving config unchanged"
                        ));
                    }
                    Some(_) => {}
                    None => {
                        providers.insert(LOCAL_PROVIDER_ID.into(), local_provider.clone());
                    }
                }
                root.insert("model".into(), json!(LOCAL_MODEL));
                if config != original {
                    updates.push((key, path, config));
                }
            }
            // Persist the previous-model record BEFORE changing any config so
            // a failed state write can abort the switch cleanly; a failed
            // config write rolls the saved state back.
            let state_before = current_state.clone();
            {
                let mut inner = self.inner.lock().unwrap();
                inner.state.previous_models = Some(std::mem::take(&mut previous));
            }
            let new_state = self.state();
            if let Err(state_err) = self.save_state(&new_state) {
                let mut inner = self.inner.lock().unwrap();
                inner.state = state_before.clone();
                return Err(format!(
                    "local switch aborted before changing OpenCode config: {state_err}"
                ));
            }
            if let Err(config_err) = write_config_updates(updates) {
                let _ = self.save_state(&state_before);
                let mut inner = self.inner.lock().unwrap();
                inner.state = state_before;
                return Err(config_err);
            }
            return Ok(());
        }

        let current_state = self.state();
        let previous = current_state.previous_models.unwrap_or_default();
        let mut updates = Vec::new();
        for (key, path, mut config) in configs {
            let original = config.clone();
            let current = config.get("model").and_then(Value::as_str).unwrap_or("");
            let local_override = current == LOCAL_MODEL
                || (current_state.provider == "local" && LEGACY_LOCAL_MODELS.contains(&current));
            if local_override {
                let root = config.as_object_mut().unwrap();
                match previous.get(&key).cloned().flatten() {
                    Some(model) => { root.insert("model".into(), json!(model)); }
                    None => { root.remove("model"); }
                }
            }
            if config != original {
                updates.push((key, path, config));
            }
        }
        write_config_updates(updates)?;
        let mut inner = self.inner.lock().unwrap();
        inner.state.previous_models = None;
        // Configs are already restored; clearing the saved record afterwards is
        // idempotent on retry, so surface a persistence error to the caller.
        self.save_state(&inner.state)
    }

    fn use_provider_inner(&self, provider: &str) -> Result<String, String> {
        let provider = match provider.to_ascii_lowercase().as_str() {
            "cloud" | "configured" => "configured".to_string(),
            "local" => "local".to_string(),
            _ => return Err("provider must be configured/cloud or local".into()),
        };
        if provider == "local" && !(self.child_alive() && Self::healthy()) {
            return Err("load a running local model before switching to it".into());
        }
        self.merge_config(&provider)?;
        let mut inner = self.inner.lock().unwrap();
        inner.state.provider = provider.clone();
        self.save_state(&inner.state)?;
        let message = if provider == "configured" {
            "OpenCode will use the previously configured provider/model on next start"
        } else {
            "OpenCode switched to the local GGUF provider; configuration reloads on next start"
        };
        Ok(message.into())
    }

    pub fn use_provider(&self, provider: &str) -> Result<String, String> {
        let _guard = self.op.lock().unwrap();
        self.use_provider_inner(provider)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config_dir(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir()
            .join(format!("ab-model-{label}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(dir.join(".opencode")).unwrap();
        std::fs::write(
            dir.join("opencode.local.jsonc"),
            r#"{"providers":{"agent-browser-local":{"name":"Agent Browser Local","models":{"local-model":{"modelID":"local-model"}}}}}"#,
        ).unwrap();
        dir
    }

    #[test]
    fn default_state_uses_configured_provider_and_is_stopped() {
        let s = ModelState::default();
        assert_eq!(s.provider, "configured");
        assert!(!s.running);
        assert!(s.model_path.is_none());
    }

    #[test]
    fn rejects_non_gguf_paths() {
        let dir = std::env::temp_dir();
        let m = LocalModel::new(dir);
        assert!(m.load("C:\\definitely\\missing.gguf").is_err());
    }

    #[test]
    fn validate_gguf_accepts_real_magic_and_rejects_fakes() {
        let dir = test_config_dir("validate");
        let good = dir.join("model.gguf");
        std::fs::write(&good, b"GGUF........").unwrap();
        assert_eq!(validate_gguf(&good).unwrap(), 12);

        let bad_magic = dir.join("fake.gguf");
        std::fs::write(&bad_magic, b"NOPE........").unwrap();
        assert!(validate_gguf(&bad_magic).unwrap_err().contains("bad magic"));

        let wrong_ext = dir.join("model.txt");
        std::fs::write(&wrong_ext, b"GGUF........").unwrap();
        assert!(validate_gguf(&wrong_ext).is_err());

        let too_small = dir.join("tiny.gguf");
        std::fs::write(&too_small, b"GGU").unwrap();
        assert!(validate_gguf(&too_small).is_err());

        assert!(validate_gguf(&dir.join("missing.gguf")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_switch_restores_configured_models_and_preserves_other_settings() {
        let dir = test_config_dir("restore");
        std::fs::write(
            dir.join("opencode.jsonc"),
            r#"{"model":"custom-provider/custom-model","providers":{"custom-provider":{"name":"Keep"}},"custom":{"keep":true}}"#,
        ).unwrap();
        std::fs::write(
            dir.join(".opencode").join("opencode.jsonc"),
            r#"{"mcp":{"servers":{"keep":{"type":"local"}}}}"#,
        ).unwrap();

        let model = LocalModel::new(dir.clone());
        model.merge_config("local").unwrap();

        let root_local: Value = parse_config(&std::fs::read_to_string(dir.join("opencode.jsonc")).unwrap()).unwrap();
        assert_eq!(root_local["model"], LOCAL_MODEL);
        assert_eq!(root_local["providers"]["custom-provider"]["name"], "Keep");
        assert!(root_local["providers"][LOCAL_PROVIDER_ID].is_object());
        assert_eq!(root_local["custom"]["keep"], true);
        let nested_local: Value = parse_config(&std::fs::read_to_string(
            dir.join(".opencode").join("opencode.jsonc"),
        ).unwrap()).unwrap();
        assert_eq!(nested_local["model"], LOCAL_MODEL);
        assert_eq!(nested_local["mcp"]["servers"]["keep"]["type"], "local");

        // Simulate app restart: the original model overrides are persisted in
        // the local-model state, without copying provider credentials.
        let restarted = LocalModel::new(dir.clone());
        restarted.merge_config("cloud").unwrap();
        let root_cloud: Value = parse_config(&std::fs::read_to_string(dir.join("opencode.jsonc")).unwrap()).unwrap();
        assert_eq!(root_cloud["model"], "custom-provider/custom-model");
        assert_eq!(root_cloud["providers"]["custom-provider"]["name"], "Keep");
        assert!(root_cloud["providers"][LOCAL_PROVIDER_ID].is_object());
        let nested_cloud: Value = parse_config(&std::fs::read_to_string(
            dir.join(".opencode").join("opencode.jsonc"),
        ).unwrap()).unwrap();
        assert!(nested_cloud.get("model").is_none());
        assert_eq!(nested_cloud["mcp"]["servers"]["keep"]["type"], "local");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn configured_provider_mode_does_not_force_nvidia() {
        let dir = test_config_dir("configured");
        std::fs::write(
            dir.join("opencode.jsonc"),
            r#"{"model":"other-provider/model-x","providers":{"other-provider":{"name":"Other"}}}"#,
        ).unwrap();
        let model = LocalModel::new(dir.clone());
        model.merge_config("cloud").unwrap();
        let config: Value = parse_config(&std::fs::read_to_string(dir.join("opencode.jsonc")).unwrap()).unwrap();
        assert_eq!(config["model"], "other-provider/model-x");
        assert_eq!(config["providers"]["other-provider"]["name"], "Other");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jsonc_parser_accepts_comments_and_trailing_commas() {
        let config = parse_config(r#"{
          // user comment
          "model": "provider/model",
          "other": {"keep": true,},
        }"#).unwrap();
        assert_eq!(config["model"], "provider/model");
        assert_eq!(config["other"]["keep"], true);
    }

    #[test]
    fn config_rename_failure_rolls_back_earlier_files() {
        let dir = test_config_dir("rollback");
        let first = dir.join("opencode.jsonc");
        let second = dir.join(".opencode").join("opencode.jsonc");
        std::fs::write(&first, "original-root").unwrap();
        std::fs::create_dir(&second).unwrap();
        let first_tmp = dir.join("first.tmp");
        let second_tmp = dir.join(".opencode").join("second.tmp");
        std::fs::write(&first_tmp, "updated-root").unwrap();
        std::fs::write(&second_tmp, "updated-nested").unwrap();
        let staged = vec![
            (
                "root".to_string(),
                first.clone(),
                first_tmp,
                Some(b"original-root".to_vec()),
            ),
            (
                "nested".to_string(),
                second.clone(),
                second_tmp,
                None,
            ),
        ];

        assert!(commit_config_renames(&staged).is_err());
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "original-root");
        assert!(second.is_dir());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn state_save_failure_is_reported_without_replacing_existing_state() {
        let dir = test_config_dir("state-failure");
        let state_path = LocalModel::state_path(&dir);
        std::fs::create_dir(&state_path).unwrap();
        let model = LocalModel::new(dir.clone());
        assert!(model.save_state(&model.state()).is_err());
        assert!(state_path.is_dir());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn state_save_replaces_existing_file_atomically() {
        let dir = test_config_dir("state-replace");
        let state_path = LocalModel::state_path(&dir);
        std::fs::write(&state_path, r#"{"provider":"broken"}"#).unwrap();
        let model = LocalModel::new(dir.clone());
        let mut state = model.state();
        state.provider = "configured".into();
        state.previous_models = Some(BTreeMap::from([
            ("opencode.jsonc".into(), Some("provider/model".into())),
        ]));
        model.save_state(&state).unwrap();
        let persisted: ModelState =
            serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
        assert_eq!(persisted.provider, "configured");
        assert_eq!(
            persisted.previous_models.unwrap()["opencode.jsonc"].as_deref(),
            Some("provider/model")
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
