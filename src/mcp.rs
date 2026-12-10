//! MCP stdio server exposing cursor-level browser control to OpenCode.

use rmcp::{
    handler::server::wrapper::Parameters,
    schemars::JsonSchema,
    tool, tool_router,
    transport::stdio,
    ErrorData as McpError, ServiceExt,
};
use serde::Deserialize;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ipc;

/// Shared files live in the user profile, never inside the install directory
/// so an update cannot overwrite them. Override with AGENT_BROWSER_SHARED_DIR.
pub(crate) const MAX_SHARED_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) fn shared_root() -> PathBuf {
    if let Ok(dir) = std::env::var("AGENT_BROWSER_SHARED_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join("Agent Browser").join("shared")
}

/// Windows canonicalize() returns `\\?\C:\...`; strip that prefix so paths
/// can be compared with the plain paths OpenCode and scripts use.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix("\\\\?\\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// Canonicalize as far as exists, then append the remaining components. This
/// lets a write create a new nested folder while still detecting symlink or
/// `..` escapes.
fn canonicalize_loose(path: &Path) -> PathBuf {
    if let Ok(found) = fs::canonicalize(path) {
        return strip_verbatim(found);
    }
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path;
    let base = loop {
        if let Ok(found) = fs::canonicalize(current) {
            break strip_verbatim(found);
        }
        if let Some(name) = current.file_name() {
            missing.push(name.to_os_string());
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => return path.to_path_buf(),
        }
    };
    let mut result = base;
    for name in missing.iter().rev() {
        result.push(name);
    }
    result
}

/// Resolve a user-supplied relative path inside the shared root. Absolute
/// paths, `..`, and symlinks that leave the folder are rejected.
pub(crate) fn resolve_within(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.trim().is_empty() {
        return Ok(canonicalize_loose(root));
    }
    let path = Path::new(rel);
    if path.is_absolute()
        || path.components().any(|c| {
            matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))
        })
    {
        return Err("path must stay inside the shared folder".to_string());
    }
    let root_norm = canonicalize_loose(root);
    let resolved = canonicalize_loose(&root.join(path));
    if !resolved.starts_with(&root_norm) || resolved == root_norm {
        return Err("path escapes the shared folder".to_string());
    }
    Ok(resolved)
}
use crate::protocol::{Command, MouseButton, Response};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScreenshotParams {
    /// Absolute path. Defaults save a downscaled JPEG (extension becomes .jpg).
    pub path: String,
    /// Layout ID from browser_layout: capture just that element's region
    /// (canvas, video preview, modal) instead of the full window.
    #[serde(default)]
    pub id: Option<String>,
    /// true keeps the native-resolution PNG (costly to read — rarely needed).
    #[serde(default)]
    pub full_quality: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PointParams {
    /// Screen X coordinate (must be inside the page viewport).
    pub x: i32,
    /// Screen Y coordinate (must be inside the page viewport).
    pub y: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ClickParams {
    pub x: i32,
    pub y: i32,
    /// left, right, or middle
    pub button: String,
    /// "screen" (default) or "page". Page coords come from browser_layout's
    /// page_x/page_y or browser_screenshot; screen coords come from sx/sy.
    pub space: Option<String>,
    /// Set true to get {changed:true|false} back: the click runs as a DOM
    /// click at the same point and the page fingerprint is compared after.
    #[serde(default)]
    pub verify: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FilesDrawerParams {
    /// true opens, false closes, omitted toggles.
    pub open: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SharedPathParams {
    /// Path relative to the shared folder; empty means the folder itself.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SharedWriteParams {
    /// Path relative to the shared folder (directories are created).
    pub path: String,
    /// UTF-8 text to write (max 2 MB).
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScrollParams {
    pub x: i32,
    pub y: i32,
    pub dx: i32,
    pub dy: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TextParams {
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WaitForTextParams {
    /// Text to wait for in the active tab (case-insensitive substring of
    /// the page title or visible text).
    pub text: String,
    /// Give up after this many milliseconds (default 10000, clamped 100..=30000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Delay between page-text polls (default 250, clamped 50..=1000).
    #[serde(default)]
    pub poll_ms: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct KeyParams {
    /// Enter, Tab, Escape, Backspace, or Ctrl+L
    pub key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IndexParams {
    pub index: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DockParams {
    /// left, bottom, or toggle
    pub mode: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LayoutParams {
    /// Force a fresh DOM scan instead of using the cached snapshot.
    pub refresh: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IdParams {
    /// Element ID from browser_layout, e.g. e7.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ClickIdParams {
    /// Element ID from browser_layout, e.g. e7.
    pub id: String,
    /// Set true to get {changed:true|false} back: the page fingerprint is
    /// compared before and ~300 ms after the click.
    #[serde(default)]
    pub verify: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DragIdParams {
    /// Layout ID of the element to drag (e.g. "e12").
    pub from: String,
    /// Layout ID of the element to drop onto.
    pub to: String,
    /// Interpolated move steps for pointer-style drags. Default 10, max 60.
    #[serde(default)]
    pub steps: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DragParams {
    /// Start point.
    pub from_x: i32,
    pub from_y: i32,
    /// End point (drop/release).
    pub to_x: i32,
    pub to_y: i32,
    /// left, right, or middle. Default left.
    #[serde(default)]
    pub button: Option<String>,
    /// Interpolated move steps. Default 12 (OS drag) / 10 (page drag), max 60.
    #[serde(default)]
    pub steps: Option<u32>,
    /// "screen" (default: real mouse drag) or "page" (synthetic in-page drag
    /// using page_x/page_y coordinates; works for sliders and canvas apps
    /// without moving the real cursor).
    #[serde(default)]
    pub space: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScrollToParams {
    /// Element ID from browser_layout to scroll into centre view.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FillParams {
    /// Text to insert.
    pub text: String,
    /// Layout ID (eN) from browser_layout.
    pub id: Option<String>,
    /// Placeholder, aria-label, id, name or nearby text to find the field.
    pub target: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TypeIdParams {
    /// Element ID from browser_layout, e.g. e7.
    pub id: String,
    /// Text to type.
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScrollDomParams {
    /// Horizontal pixels; positive scrolls right.
    pub dx: i32,
    /// Vertical pixels; positive scrolls down.
    pub dy: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UrlParams {
    /// Absolute URL (any scheme), or a bare host such as example.com.
    pub url: String,
    /// Set true to replace the current tab. Default false opens a new tab so
    /// the agent never destroys the page the user is looking at.
    #[serde(default)]
    pub reuse: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NewTabParams {
    /// Optional URL (or bare host) to load in the new tab.
    pub url: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SavedLinksParams {
    /// Optional case-insensitive substring matched against labels and URLs
    /// ("facebook", "tiktok", "github.com/me"). Omit to list every link.
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OpenSavedParams {
    /// Exact saved label from the user's Settings (case-insensitive), e.g. "Facebook".
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UploadFilesParams {
    /// Absolute local file path to attach.
    pub path: String,
    /// CSS selector for the file input. Defaults to input[type=file] (first match).
    #[serde(default)]
    pub selector: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DownloadParams {
    /// Direct http(s) file URL (audio, PDF, image, document). Bare hosts get https://.
    pub url: String,
    /// Optional filename; saved inside the user's Agent Browser downloads folder.
    #[serde(default)]
    pub filename: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SaveImageParams {
    /// Image index from browser_page_state media[] (tag:"img", field "index").
    pub index: usize,
    /// Optional filename; saved inside the user's Agent Browser downloads folder.
    #[serde(default)]
    pub filename: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PolicyParams {
    /// Re-read agent-policy.json before returning it.
    pub reload: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ModelPathParams {
    /// Absolute path to a .gguf model file.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ModelProviderParams {
    /// configured (cloud is a legacy alias) or local.
    pub provider: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchParams {
    /// Search text. URL-encoded automatically.
    pub query: String,
    /// google (default), bing, or ddg
    pub engine: Option<String>,
    /// Set true to search in the current tab. Default false opens a new tab.
    #[serde(default)]
    pub reuse: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct HelpParams {
    /// Tool name to look up; omit to list all tools.
    pub tool: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ActParams {
    /// Sequential steps, e.g. [{"op":"navigate","url":"..."},{"op":"click_id","id":"e3"}].
    pub steps: Vec<crate::protocol::ActStep>,
}

/// Agent navigation never replaces the user's current tab unless explicitly
/// asked to. The harness toolbar still uses `Command::Navigate` directly for
/// the user's own address-bar actions.
fn agent_navigate(url: String, reuse: Option<bool>) -> Command {
    if reuse.unwrap_or(false) {
        Command::Navigate { url }
    } else {
        Command::NewTab { url: Some(url) }
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) const WAIT_DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub(crate) const WAIT_MIN_TIMEOUT_MS: u64 = 100;
pub(crate) const WAIT_MAX_TIMEOUT_MS: u64 = 30_000;
pub(crate) const WAIT_DEFAULT_POLL_MS: u64 = 250;
pub(crate) const WAIT_MIN_POLL_MS: u64 = 50;
pub(crate) const WAIT_MAX_POLL_MS: u64 = 1_000;

/// Clamp caller-supplied wait parameters to sane bounds.
fn clamp_wait_ms(timeout_ms: Option<u64>, poll_ms: Option<u64>) -> (u64, u64) {
    let timeout = timeout_ms
        .unwrap_or(WAIT_DEFAULT_TIMEOUT_MS)
        .clamp(WAIT_MIN_TIMEOUT_MS, WAIT_MAX_TIMEOUT_MS);
    let poll = poll_ms
        .unwrap_or(WAIT_DEFAULT_POLL_MS)
        .clamp(WAIT_MIN_POLL_MS, WAIT_MAX_POLL_MS);
    (timeout, poll)
}

/// Haystack for wait matching: title + visible text from a PageText JSON
/// payload, or the raw payload itself when it is not JSON.
fn page_text_haystack(raw: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
        let title = value.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let text = value.get("text").and_then(|v| v.as_str()).unwrap_or("");
        return format!("{title}\n{text}");
    }
    raw.to_string()
}

fn page_text_matches(raw: &str, needle: &str) -> bool {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    page_text_haystack(raw).to_lowercase().contains(&needle)
}

fn page_text_title_url(raw: &str) -> (String, String) {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
        let title = value.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let url = value.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
        return (title, url);
    }
    (String::new(), String::new())
}

/// Compact, copyable usage reference for weak tool-calling models.
fn help_json(filter: Option<&str>) -> String {
    let entries: &[(&str, &str, &str)] = &[
        ("browser_layout", "List interactive elements with IDs.", "{\"refresh\":false}"),
        ("browser_click_id", "DOM-click an element by ID (no cursor movement). verify:true reports ok/changed/kind and retries no-effect plain-button clicks via OS mouse.", "{\"id\":\"e3\"}"),
        ("browser_type_id", "Fill an input or contenteditable by layout ID; refuses non-textbox/password targets.", "{\"id\":\"e5\",\"text\":\"hello\"}"),
        ("browser_fill", "Fill a textbox by placeholder/label; auto-scrolls into view.", "{\"target\":\"Message\",\"text\":\"hello\"}"),
        ("browser_page_text", "Read the active tab's title, URL, text, safe control labels and tab metadata. Never reads field values or switches tabs.", "{}"),
        ("browser_wait_for_text", "Poll page text until it contains text (case-insensitive; title or visible text) or timeout. Returns {found, waited_ms, polls, title, url}; timeout is found:false, not an error. Never switches tabs.", "{\"text\":\"Done\",\"timeout_ms\":10000}"),
        ("browser_page_elements", "Raw interactive element list.", "{}"),
        ("browser_hover", "Hover an element by ID and refresh layout.", "{\"id\":\"e4\"}"),
        ("browser_search", "Search the web in a NEW tab; query is encoded for you.", "{\"query\":\"local model guide\"}"),
        ("browser_navigate", "Open a URL in a NEW tab; never replaces the user's current tab.", "{\"url\":\"https://example.com\"}"),
        ("browser_new_tab", "Open a new tab, optionally at a URL.", "{\"url\":\"https://example.com\"}"),
        ("browser_back", "Go back in history.", "{}"),
        ("browser_forward", "Go forward in history.", "{}"),
        ("browser_reload", "Reload the active tab.", "{}"),
        ("browser_list_tabs", "List open tabs.", "{}"),
        ("browser_focus_tab", "Click/focus a tab by index in the top tab bar.", "{\"index\":0}"),
        ("browser_close_tab", "Close a tab by index.", "{\"index\":2}"),
        ("browser_scroll_dom", "Scroll by pixels; dy>0 scrolls down.", "{\"dx\":0,\"dy\":300}"),
        ("browser_scroll_into_view", "Scroll to text into centre view.", "{\"text\":\"Submit\"}"),
        ("browser_move", "Move the real mouse to a screen point.", "{\"x\":800,\"y\":400}"),
        ("browser_click", "Click a screen point.", "{\"x\":800,\"y\":400,\"button\":\"left\"}"),
        ("browser_type", "DOM-fill the focused textbox (handles contenteditable).", "{\"text\":\"hello\"}"),
        ("browser_key", "Press a key or chord.", "{\"key\":\"Enter\"}"),
        ("browser_get_viewport", "Get the page rectangle.", "{}"),
        ("browser_screenshot", "Save an image of the page or one element (id). Downscaled JPEG by default; full_quality:true for native PNG. Last resort for reading.", "{\"path\":\"C:\\\\temp\\\\page.png\",\"id\":\"e12\"}"),
        ("browser_page_state", "One-call page state: fresh control IDs, video/canvas/img positions and playback, dialogs, progress text. Prefer over screenshots.", "{}"),
        ("browser_save_image", "Download an in-page image by its browser_page_state media index (works for blob:/generated images). Saved to your Agent Browser downloads folder.", "{\"index\":0,\"filename\":\"image.png\"}"),
        ("browser_download", "Download any web file (audio, PDF, image, document) by URL into your Agent Browser downloads folder. Web files only; never bypass logins or paywalls.", "{\"url\":\"https://example.com/file.pdf\",\"filename\":\"file.pdf\"}"),
        ("browser_upload_files", "Attach a local file to the page file input (default input[type=file]) without the native picker. Absolute local path; fires input+change like a real pick.", "{\"path\":\"C:\\\\media\\\\video.mp4\"}"),
        ("browser_dock", "Dock terminal left or bottom.", "{\"mode\":\"left\"}"),
        ("browser_focus", "Bring the harness window forward.", "{}"),
        ("browser_policy", "Read policy; reload=true re-reads file.", "{\"reload\":false}"),
        ("browser_model_status", "Read local model status.", "{}"),
        ("browser_model_load", "Load a .gguf and switch to local.", "{\"path\":\"C:\\\\models\\\\m.gguf\"}"),
        ("browser_model_use", "Use the configured OpenCode provider or the local GGUF provider.", "{\"provider\":\"configured\"}"),
        ("browser_model_stop", "Stop the local model server.", "{}"),
        ("browser_help", "Show this reference; filter by tool name.", "{\"tool\":\"browser_click_id\"}"),
        ("browser_scroll", "Scroll at a point (dy>0 down).", "{\"x\":800,\"y\":400,\"dx\":0,\"dy\":300}"),
        ("browser_scroll_to", "Scroll a layout element into centre view by ID.", "{\"id\":\"e7\"}"),
        ("browser_drag_id", "Synthetic in-page drag from one layout element to another (HTML5 DnD or pointer events).", "{\"from\":\"e12\",\"to\":\"e4\"}"),
        ("browser_drag", "Drag between two points; space:page = synthetic (sliders/canvas), space:screen = real OS drag.", "{\"from_x\":100,\"from_y\":200,\"to_x\":100,\"to_y\":320,\"space\":\"page\"}"),
        ("browser_act", "Run a validated browser sequence in one call.", "{\"steps\":[{\"op\":\"navigate\",\"url\":\"https://example.com\"},{\"op\":\"text\"}]}"),
        ("browser_files", "Toggle the shared-files drawer over the page.", "{\"open\":true}"),
        ("browser_saved_links", "Read the user's saved account links (label + URL, never credentials). Use query for one match; omit to list all. Read-only.", "{\"query\":\"facebook\"}"),
        ("browser_open_saved", "Open one saved account link by its exact label in a NEW tab (current tab preserved). The catalog is not returned.", "{\"name\":\"Facebook\"}"),
        ("browser_shared_dir", "Show the shared files folder (user profile).", "{}"),
        ("browser_shared_list", "List shared files.", "{\"path\":\"notes\"}"),
        ("browser_shared_read", "Read shared UTF-8 text.", "{\"path\":\"notes/a.txt\"}"),
        ("browser_shared_write", "Write shared UTF-8 text.", "{\"path\":\"a.txt\",\"text\":\"hello\"}"),
    ];
    let selected: Vec<serde_json::Value> = entries
        .iter()
        .filter(|(name, _, _)| filter.map(|f| f.eq_ignore_ascii_case(name)).unwrap_or(true))
        .map(|(name, usage, example)| serde_json::json!({
            "tool": name, "use": usage, "example": example,
        }))
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "recipe": [
            "search -> browser_search {query} (new tab by default)",
            "open -> browser_navigate {url} (new tab by default); reuse:true only when the user asks to replace the current tab",
            "read -> browser_page_text, then browser_layout",
            "wait -> browser_wait_for_text {text, timeout_ms?} polls page text; found:false on timeout is not an error",
            "download image -> browser_page_state (media[].index), then browser_save_image {index}",
            "download file -> browser_download {url, filename?} for audio/PDF/documents/web files",
            "upload file -> browser_upload_files {path, selector?} attaches a local file to the page file input (no native picker)",
            "click -> browser_click_id {id}; if id rejected, browser_layout {refresh:true}",
            "hover -> browser_hover {id}, then browser_click_id on the revealed menu",
            "fill -> browser_fill {target:\"Message\",text:\"...\"} or browser_type_id {id,text}; both handle contenteditable, then browser_key {key:\"Enter\"}",
            "accounts -> browser_open_saved {name} to open one saved link in a new tab; browser_saved_links {query?} only when the user asks to view links",
            "drag -> browser_drag_id {from,to} for element drags; browser_drag {space:\"page\"} for sliders/canvas; space:\"screen\" for real-mouse drags",
            "scroll -> browser_scroll_to {id} or browser_scroll_into_view {text} first; browser_scroll (wheel) only for canvas-locked pages",
            "files -> browser_shared_dir, then browser_shared_list/read/write (sandboxed to the user-profile shared folder)"
        ],
        "tools": selected,
    }))
    .unwrap_or_else(|_| "{\"tools\":[]}".to_string())
}

/// Re-scan the DOM immediately before an ID-based action when the policy
/// allows it. The cached layout goes stale the instant a page re-renders
/// (e.g. after submitting a prompt), which otherwise makes `e7` point at a
/// different button than it did when it was read.
async fn ensure_fresh_layout() -> Result<(), McpError> {
    let raw = pack(ipc::call(Command::GetPolicy { reload: false }).await)?;
    let fresh = serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("fresh_layout_actions").and_then(|b| b.as_bool()))
        .unwrap_or(true);
    if fresh {
        let _ = pack(ipc::call(Command::Layout { refresh: true }).await)?;
    }
    Ok(())
}

fn pack(r: Result<Response, String>) -> Result<String, McpError> {
    match r {
        Ok(Response::Text { text }) => Ok(text),
        Ok(resp) => serde_json::to_string(&resp)
            .map_err(|e| McpError::internal_error(e.to_string(), None)),
        Err(msg) => Err(McpError::internal_error(msg, None)),
    }
}

#[derive(Clone)]
pub struct BrowserService;

#[tool_router(server_handler)]
impl BrowserService {
    #[tool(description = "Save page PNG. {\"path\":\"C:\\\\temp\\\\p.png\"}")]
    async fn browser_screenshot(
        &self,
        Parameters(p): Parameters<ScreenshotParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::Screenshot {
            path: p.path,
            id: p.id,
            region: None,
            full_quality: p.full_quality,
        }).await)
    }

    #[tool(description = "Structured page state in one call: interactive controls with fresh IDs, video/canvas/img elements with positions and playback state, open dialogs, progress text. Read this instead of taking screenshots. {}")]
    async fn browser_page_state(
        &self,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::PageState).await)
    }

    #[tool(description = "Move real mouse. {\"x\":800,\"y\":400}")]
    async fn browser_move(
        &self,
        Parameters(p): Parameters<PointParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::Move { x: p.x, y: p.y }).await)
    }

    #[tool(description = "Click point. {\"x\":800,\"y\":400,\"button\":\"left\",\"space\":\"screen\"}; space=page converts layout page_x/page_y or screenshot pixels")]
    async fn browser_click(
        &self,
        Parameters(p): Parameters<ClickParams>,
    ) -> Result<String, McpError> {
        let button = match p.button.to_lowercase().as_str() {
            "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            other => {
                return Err(McpError::invalid_params(
                    format!("button must be left, right, or middle; got {other}"),
                    None,
                ))
            }
        };
        let (x, y) = if p.space.as_deref() == Some("page") {
            // Screenshot pixels and layout page_x/page_y are CSS page
            // coordinates; translate them into the physical viewport before
            // the OS-level click. Existing screen-space calls are unchanged.
            let raw = pack(ipc::call(Command::GetViewport).await)?;
            let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
            let viewport = parsed.get("viewport").unwrap_or(&parsed);
            let origin_x = viewport.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let origin_y = viewport.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            (origin_x + p.x, origin_y + p.y)
        } else {
            (p.x, p.y)
        };
        pack(ipc::call(Command::Click { x, y, button, verify: p.verify }).await)
    }

    #[tool(description = "Scroll at point (dy>0 down). {\"x\":800,\"y\":400,\"dx\":0,\"dy\":300}")]
    async fn browser_scroll(
        &self,
        Parameters(p): Parameters<ScrollParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::Scroll { x: p.x, y: p.y, dx: p.dx, dy: p.dy }).await)
    }

    #[tool(description = "Type into the focused textbox via DOM fill (handles contenteditable). {\"text\":\"hello\"}")]
    async fn browser_type(
        &self,
        Parameters(p): Parameters<TextParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::DomFill {
            id: None, target: None, text: p.text,
        }).await)
    }

    #[tool(description = "Press key or chord. {\"key\":\"Ctrl+C\"}")]
    async fn browser_key(
        &self,
        Parameters(p): Parameters<KeyParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::Key { key: p.key }).await)
    }

    #[tool(description = "Drag one layout element onto another (synthetic in-page drag; HTML5 DnD or pointer events). Returns {path,dropped,moved}. {\"from\":\"e12\",\"to\":\"e4\"}")]
    async fn browser_drag_id(
        &self,
        Parameters(p): Parameters<DragIdParams>,
    ) -> Result<String, McpError> {
        ensure_fresh_layout().await?;
        pack(ipc::call(Command::DragId {
            from: p.from,
            to: p.to,
            steps: p.steps,
        }).await)
    }

    #[tool(description = "Drag between two points. space:\"page\" = synthetic in-page drag (sliders, canvas, no real cursor); space:\"screen\" = real OS mouse drag (default). Returns path/moved or drag result. {\"from_x\":100,\"from_y\":200,\"to_x\":100,\"to_y\":320,\"space\":\"page\"}")]
    async fn browser_drag(
        &self,
        Parameters(p): Parameters<DragParams>,
    ) -> Result<String, McpError> {
        let button = match p.button.as_deref().unwrap_or("left").to_lowercase().as_str() {
            "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            other => {
                return Err(McpError::invalid_params(
                    format!("button must be left, right, or middle; got {other}"),
                    None,
                ))
            }
        };
        pack(ipc::call(Command::Drag {
            from_x: p.from_x,
            from_y: p.from_y,
            to_x: p.to_x,
            to_y: p.to_y,
            button,
            steps: p.steps,
            space: p.space,
        }).await)
    }

    #[tool(description = "Scroll a layout element into centre view by ID. {\"id\":\"e7\"}")]
    async fn browser_scroll_to(
        &self,
        Parameters(p): Parameters<ScrollToParams>,
    ) -> Result<String, McpError> {
        ensure_fresh_layout().await?;
        pack(ipc::call(Command::ScrollTo { id: p.id }).await)
    }

    #[tool(description = "Get page rectangle. {}")]
    async fn browser_get_viewport(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::GetViewport).await)
    }

    #[tool(description = "List open tabs. {}")]
    async fn browser_list_tabs(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::ListTabs).await)
    }

    #[tool(description = "Close a tab. {\"index\":2}")]
    async fn browser_close_tab(
        &self,
        Parameters(p): Parameters<IndexParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::CloseTab { index: p.index }).await)
    }

    #[tool(description = "Focus a tab. {\"index\":0}")]
    async fn browser_focus_tab(
        &self,
        Parameters(p): Parameters<IndexParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::FocusTab { index: p.index }).await)
    }

    #[tool(description = "List elements with IDs. {\"refresh\":false}")]
    async fn browser_layout(
        &self,
        Parameters(p): Parameters<LayoutParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::Layout { refresh: p.refresh.unwrap_or(false) }).await)
    }

    #[tool(description = "Click by layout ID in the DOM (no cursor movement). With verify:true the result reports whether the page reacted ({ok,changed,kind}); a no-effect click on a plain button retries once via the OS mouse (via:\"os-mouse\") — submit/link targets are never auto-retried. {\"id\":\"e3\"}")]
    async fn browser_click_id(
        &self,
        Parameters(p): Parameters<ClickIdParams>,
    ) -> Result<String, McpError> {
        ensure_fresh_layout().await?;
        // ID clicks are DOM-targeted by default: exact element, no cursor movement.
        pack(ipc::call(Command::DomClick { id: p.id, verify: p.verify }).await)
    }

    #[tool(description = "Fill a textbox or contenteditable by layout ID in one DOM call; refuses non-textbox and password targets explicitly (ok:false). {\"id\":\"e5\",\"text\":\"hello\"}")]
    async fn browser_type_id(
        &self,
        Parameters(p): Parameters<TypeIdParams>,
    ) -> Result<String, McpError> {
        ensure_fresh_layout().await?;
        pack(ipc::call(Command::DomFill {
            id: Some(p.id), target: None, text: p.text,
        }).await)
    }

    #[tool(description = "Fill a textbox/contenteditable by placeholder or label; scrolls it into view. {\"target\":\"Message\",\"text\":\"hello\"}")]
    async fn browser_fill(
        &self,
        Parameters(p): Parameters<FillParams>,
    ) -> Result<String, McpError> {
        if p.id.is_none() && p.target.is_none() {
            return Err(McpError::invalid_params("browser_fill needs id or target", None));
        }
        if p.id.is_some() {
            ensure_fresh_layout().await?;
        }
        pack(ipc::call(Command::DomFill {
            id: p.id, target: p.target, text: p.text,
        }).await)
    }

    #[tool(description = "Read the active tab's title, URL, visible text (including visible editable drafts), safe control labels and tab metadata. Never reads input/password values or switches tabs. {}")]
    async fn browser_page_text(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::PageText).await)
    }

    #[tool(description = "Poll the active tab's page text until it contains text (case-insensitive substring of title or visible text) or timeout_ms elapses (default 10000, clamped 100..30000; poll_ms default 250, clamped 50..1000). Returns JSON {found, waited_ms, polls, title, url}; a timeout is found:false, not an error. Never switches tabs. {\"text\":\"Done\",\"timeout_ms\":10000}")]
    async fn browser_wait_for_text(
        &self,
        Parameters(p): Parameters<WaitForTextParams>,
    ) -> Result<String, McpError> {
        if p.text.trim().is_empty() {
            return Err(McpError::invalid_params(
                "browser_wait_for_text needs non-empty text",
                None,
            ));
        }
        let (timeout_ms, poll_ms) = clamp_wait_ms(p.timeout_ms, p.poll_ms);
        let start = Instant::now();
        let mut polls: u64 = 0;
        let mut last_raw = String::new();
        let mut found = false;
        loop {
            polls += 1;
            last_raw = pack(ipc::call(Command::PageText).await)?;
            if page_text_matches(&last_raw, &p.text) {
                found = true;
                break;
            }
            if start.elapsed().as_millis() as u64 >= timeout_ms {
                break;
            }
            tokio::time::sleep(Duration::from_millis(poll_ms)).await;
        }
        let (title, url) = page_text_title_url(&last_raw);
        Ok(serde_json::json!({
            "found": found,
            "waited_ms": start.elapsed().as_millis() as u64,
            "polls": polls,
            "text": p.text,
            "title": title,
            "url": url,
        })
        .to_string())
    }

    #[tool(description = "Raw interactive elements. {}")]
    async fn browser_page_elements(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::PageElements).await)
    }

    #[tool(description = "JS scroll by pixels. {\"dx\":0,\"dy\":300}")]
    async fn browser_scroll_dom(
        &self,
        Parameters(p): Parameters<ScrollDomParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::ScrollDom { dx: p.dx, dy: p.dy }).await)
    }

    #[tool(description = "Scroll to matching text. {\"text\":\"Submit\"}")]
    async fn browser_scroll_into_view(
        &self,
        Parameters(p): Parameters<TextParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::ScrollIntoView { text: p.text }).await)
    }

    #[tool(description = "Dock terminal. {\"mode\":\"left\"}")]
    async fn browser_dock(
        &self,
        Parameters(p): Parameters<DockParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::Dock { mode: p.mode }).await)
    }

    #[tool(description = "Open a URL in a NEW tab by default; the user's current tab is never replaced. Use {\"url\":\"...\",\"reuse\":true} only to replace the current tab. {\"url\":\"https://example.com\"}")]
    async fn browser_navigate(
        &self,
        Parameters(p): Parameters<UrlParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(agent_navigate(p.url, p.reuse)).await)
    }

    #[tool(description = "Open a new tab. {\"url\":\"https://example.com\"}")]
    async fn browser_new_tab(
        &self,
        Parameters(p): Parameters<NewTabParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::NewTab { url: p.url }).await)
    }

    #[tool(description = "Go back in history. {}")]
    async fn browser_back(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::Back).await)
    }

    #[tool(description = "Go forward in history. {}")]
    async fn browser_forward(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::Forward).await)
    }

    #[tool(description = "Reload the active tab. {}")]
    async fn browser_reload(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::Reload).await)
    }

    #[tool(description = "Read policy. {\"reload\":false}")]
    async fn browser_policy(
        &self,
        Parameters(p): Parameters<PolicyParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::GetPolicy { reload: p.reload.unwrap_or(false) }).await)
    }

    #[tool(description = "Bring harness window forward. {}")]
    async fn browser_focus(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::Focus).await)
    }

    #[tool(description = "Read local model status. {}")]
    async fn browser_model_status(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::ModelStatus).await)
    }

    #[tool(description = "Load a GGUF file. {\"path\":\"C:\\\\models\\\\m.gguf\"}")]
    async fn browser_model_load(
        &self,
        Parameters(p): Parameters<ModelPathParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::ModelLoad { path: p.path }).await)
    }

    #[tool(description = "Use the configured OpenCode provider (configured; legacy alias cloud) or the local GGUF provider. {\"provider\":\"configured\"}")]
    async fn browser_model_use(
        &self,
        Parameters(p): Parameters<ModelProviderParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::ModelUse { provider: p.provider }).await)
    }

    #[tool(description = "Stop local model server. {}")]
    async fn browser_model_stop(&self) -> Result<String, McpError> {
        pack(ipc::call(Command::ModelStop).await)
    }

    #[tool(description = "Search the web in a NEW tab by default; current tab is never replaced. {\"query\":\"local model guide\"}")]
    async fn browser_search(
        &self,
        Parameters(p): Parameters<SearchParams>,
    ) -> Result<String, McpError> {
        let base = match p.engine.as_deref().unwrap_or("google").to_ascii_lowercase().as_str() {
            "bing" => "https://www.bing.com/search?q=",
            "ddg" | "duckduckgo" => "https://duckduckgo.com/?q=",
            _ => "https://www.google.com/search?q=",
        };
        pack(ipc::call(agent_navigate(
            format!("{base}{}", url_encode(&p.query)), p.reuse,
        )).await)
    }

    #[tool(description = "Hover an element by ID and refresh layout. Example: {\"id\":\"e4\"}")]
    async fn browser_hover(
        &self,
        Parameters(p): Parameters<IdParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::HoverId { id: p.id }).await)
    }

    #[tool(description = "Run a short browser sequence in one call. navigate opens a NEW tab by default; set reuse:true to replace the current tab. Example: {\"steps\":[{\"op\":\"navigate\",\"url\":\"https://example.com\"},{\"op\":\"text\"}]}")]
    async fn browser_act(
        &self,
        Parameters(p): Parameters<ActParams>,
    ) -> Result<String, McpError> {
        if p.steps.is_empty() || p.steps.len() > 20 {
            return Err(McpError::invalid_params("steps must contain 1 to 20 actions", None));
        }
        let mut results = Vec::new();
        for (i, step) in p.steps.iter().enumerate() {
            let op = step.op.to_ascii_lowercase();
            let outcome: Result<String, McpError> = match op.as_str() {
                "navigate" => {
                    let url = step.url.clone().ok_or_else(|| {
                        McpError::invalid_params("navigate needs url", None)
                    })?;
                    pack(ipc::call(agent_navigate(url, step.reuse)).await)
                }
                "click_id" => {
                    let id = step.id.clone().ok_or_else(|| {
                        McpError::invalid_params("click_id needs id", None)
                    })?;
                    ensure_fresh_layout().await?;
                    pack(ipc::call(Command::DomClick { id, verify: None }).await)
                }
                "type_id" => {
                    let id = step.id.clone().ok_or_else(|| {
                        McpError::invalid_params("type_id needs id", None)
                    })?;
                    let text = step.text.clone().ok_or_else(|| {
                        McpError::invalid_params("type_id needs text", None)
                    })?;
                    ensure_fresh_layout().await?;
                    pack(ipc::call(Command::DomFill {
                        id: Some(id), target: None, text,
                    }).await)
                }
                "key" => {
                    let key = step.key.clone().ok_or_else(|| {
                        McpError::invalid_params("key needs key", None)
                    })?;
                    pack(ipc::call(Command::Key { key }).await)
                }
                "scroll" => pack(ipc::call(Command::ScrollDom {
                    dx: step.dx.unwrap_or(0), dy: step.dy.unwrap_or(0),
                }).await),
                "text" => pack(ipc::call(Command::PageText).await),
                "layout" => pack(ipc::call(Command::Layout { refresh: false }).await),
                "wait" => {
                    let ms = step.ms.unwrap_or(100).min(5000);
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                    Ok(format!("waited {ms}ms"))
                }
                other => Err(McpError::invalid_params(
                    format!("unknown act op: {other}"), None,
                )),
            };
            let value = outcome.map_err(|e| {
                McpError::internal_error(format!("step {} ({op}) failed: {e}", i + 1), None)
            })?;
            results.push(serde_json::json!({ "step": i + 1, "op": op, "result": value }));
        }
        Ok(serde_json::json!({ "status": "ok", "steps": results }).to_string())
    }

    #[tool(description = "Show usage recipes and JSON examples. Example: {\"tool\":\"browser_click_id\"}")]
    async fn browser_help(
        &self,
        Parameters(p): Parameters<HelpParams>,
    ) -> Result<String, McpError> {
        let json = help_json(p.tool.as_deref());
        if let Some(name) = p.tool.as_deref() {
            let value: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
            if value.get("tools").and_then(|v| v.as_array()).map(|a| a.is_empty()).unwrap_or(true) {
                return Err(McpError::invalid_params(
                    format!("unknown tool: {name}; call browser_help {{}} to list all"),
                    None,
                ));
            }
        }
        Ok(json)
    }

    #[tool(description = "Toggle the shared files drawer over the page. {\"open\":true}")]
    async fn browser_files(
        &self,
        Parameters(p): Parameters<FilesDrawerParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::FilesDrawer { open: p.open }).await)
    }

    #[tool(description = "Read the user's saved account links (label + URL only, never credentials). Pass query to fetch one match (\"facebook\"); omit it to list all. Read-only: only the user can edit these in Settings. {\"query\":\"facebook\"}")]
    async fn browser_saved_links(
        &self,
        Parameters(p): Parameters<SavedLinksParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::SavedLinks { query: p.query }).await)
    }

    #[tool(description = "Open a saved account link by its exact label in a NEW tab; the user's current tab is preserved. Only the label is needed; the full catalog is never returned. {\"name\":\"Facebook\"}")]
    async fn browser_open_saved(
        &self,
        Parameters(p): Parameters<OpenSavedParams>,
    ) -> Result<String, McpError> {
        let needle = p.name.trim();
        if needle.is_empty() {
            return Err(McpError::invalid_params("name is required", None));
        }
        let raw = pack(ipc::call(Command::SavedLinks {
            query: Some(needle.to_string()),
        }).await)?;
        let data: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| McpError::internal_error(format!("saved links response error: {e}"), None))?;
        let items = data.get("links").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let exact = items.iter().find(|item| {
            item.get("label").and_then(|v| v.as_str())
                .map(|label| label.eq_ignore_ascii_case(needle))
                .unwrap_or(false)
        });
        let chosen = match exact {
            Some(item) => item,
            None if items.len() == 1 => &items[0],
            None if items.is_empty() => {
                return Err(McpError::invalid_params(
                    format!("no saved link named '{needle}'"), None,
                ));
            }
            None => {
                let labels: Vec<&str> = items.iter()
                    .filter_map(|i| i.get("label").and_then(|v| v.as_str()))
                    .collect();
                return Err(McpError::invalid_params(
                    format!("multiple saved links match '{needle}': {}", labels.join(", ")), None,
                ));
            }
        };
        let url = chosen.get("url").and_then(|v| v.as_str()).ok_or_else(|| {
            McpError::internal_error("saved link has no URL", None)
        })?;
        pack(ipc::call(Command::NewTab { url: Some(url.to_string()) }).await)
    }

    #[tool(description = "Download any web file (audio, PDF, image, document) by URL into the Agent Browser downloads folder. Web files only: never bypass logins or paywalls. {\"url\":\"https://example.com/file.pdf\",\"filename\":\"file.pdf\"}")]
    async fn browser_download(
        &self,
        Parameters(p): Parameters<DownloadParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::Download {
            url: p.url,
            filename: p.filename,
        }).await)
    }

    #[tool(description = "Attach a local file to the page file input (default selector input[type=file]) without the native picker. Absolute local path; fires input+change like a real pick. {\"path\":\"C:\\\\media\\\\video.mp4\"}")]
    async fn browser_upload_files(
        &self,
        Parameters(p): Parameters<UploadFilesParams>,
    ) -> Result<String, McpError> {
        pack(ipc::call(Command::UploadFiles {
            paths: vec![p.path],
            selector: p.selector,
        }).await)
    }

    #[tool(description = "Save an in-page image to the Agent Browser downloads folder. Use the index from browser_page_state media[] where tag is \"img\". Works for generated/blob images that normal download clicks miss. {\"index\":0,\"filename\":\"image.png\"}")]
    async fn browser_save_image(
        &self,
        Parameters(p): Parameters<SaveImageParams>,
    ) -> Result<String, McpError> {
        let id = format!("e{}", p.index + 1);
        pack(ipc::call(Command::SaveImage {
            id,
            filename: p.filename,
        }).await)
    }

    #[tool(description = "Shared files folder in the user profile. {}")]
    async fn browser_shared_dir(&self) -> Result<String, McpError> {
        let root = shared_root();
        fs::create_dir_all(&root)
            .map_err(|e| McpError::internal_error(format!("shared folder unavailable: {e}"), None))?;
        Ok(serde_json::json!({
            "path": root.to_string_lossy(),
            "max_file_bytes": MAX_SHARED_BYTES,
        })
        .to_string())
    }

    #[tool(description = "List files in a shared folder path. {\"path\":\"notes\"}")]
    async fn browser_shared_list(
        &self,
        Parameters(p): Parameters<SharedPathParams>,
    ) -> Result<String, McpError> {
        let root = shared_root();
        fs::create_dir_all(&root)
            .map_err(|e| McpError::internal_error(format!("shared folder unavailable: {e}"), None))?;
        let target = resolve_within(&root, &p.path)
            .map_err(|e| McpError::invalid_params(e, None))?;
        let mut entries = Vec::new();
        let read = fs::read_dir(&target)
            .map_err(|e| McpError::invalid_params(format!("cannot list: {e}"), None))?;
        for entry in read.flatten() {
            let meta = entry.metadata().ok();
            entries.push(serde_json::json!({
                "name": entry.file_name().to_string_lossy(),
                "kind": if meta.as_ref().map(|m| m.is_dir()).unwrap_or(false) { "dir" } else { "file" },
                "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
            }));
        }
        entries.sort_by(|a, b| a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or("")));
        Ok(serde_json::json!({ "path": p.path, "entries": entries }).to_string())
    }

    #[tool(description = "Read UTF-8 text from the shared folder. {\"path\":\"notes/a.txt\"}")]
    async fn browser_shared_read(
        &self,
        Parameters(p): Parameters<SharedPathParams>,
    ) -> Result<String, McpError> {
        let root = shared_root();
        let target = resolve_within(&root, &p.path)
            .map_err(|e| McpError::invalid_params(e, None))?;
        let bytes = fs::metadata(&target)
            .map(|m| m.len())
            .map_err(|e| McpError::invalid_params(format!("cannot read: {e}"), None))?;
        if bytes > MAX_SHARED_BYTES {
            return Err(McpError::invalid_params(
                format!("file too large: {bytes} bytes (max {MAX_SHARED_BYTES})"), None,
            ));
        }
        let text = fs::read_to_string(&target)
            .map_err(|e| McpError::invalid_params(format!("not a UTF-8 text file: {e}"), None))?;
        Ok(serde_json::json!({ "path": p.path, "bytes": bytes, "text": text }).to_string())
    }

    #[tool(description = "Write UTF-8 text into the shared folder. {\"path\":\"a.txt\",\"text\":\"hello\"}")]
    async fn browser_shared_write(
        &self,
        Parameters(p): Parameters<SharedWriteParams>,
    ) -> Result<String, McpError> {
        let root = shared_root();
        let target = resolve_within(&root, &p.path)
            .map_err(|e| McpError::invalid_params(e, None))?;
        if target == root {
            return Err(McpError::invalid_params("a file name is required", None));
        }
        let bytes = p.text.len() as u64;
        if bytes > MAX_SHARED_BYTES {
            return Err(McpError::invalid_params(
                format!("file too large: {bytes} bytes (max {MAX_SHARED_BYTES})"), None,
            ));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| McpError::internal_error(format!("cannot create folder: {e}"), None))?;
        }
        let tmp = target.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&tmp, &p.text)
            .map_err(|e| McpError::internal_error(format!("write failed: {e}"), None))?;
        if target.exists() {
            let _ = fs::remove_file(&target);
        }
        fs::rename(&tmp, &target)
            .map_err(|e| McpError::internal_error(format!("finalize failed: {e}"), None))?;
        Ok(serde_json::json!({ "path": p.path, "bytes": bytes, "written": true }).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        agent_navigate, clamp_wait_ms, help_json, page_text_matches, page_text_title_url,
        resolve_within, url_encode,
    };
    use crate::protocol::Command;
    use std::path::Path;

    #[test]
    fn agent_navigation_defaults_to_a_new_tab() {
        let url = "https://example.com".to_string();
        assert_eq!(
            agent_navigate(url.clone(), None),
            Command::NewTab { url: Some(url.clone()) }
        );
        assert_eq!(
            agent_navigate(url.clone(), Some(false)),
            Command::NewTab { url: Some(url.clone()) }
        );
        // Explicit opt-in is the only way to replace the current tab.
        assert_eq!(
            agent_navigate(url.clone(), Some(true)),
            Command::Navigate { url }
        );
    }

    #[test]
    fn query_encoding_is_stable() {
        assert_eq!(url_encode("a b&c"), "a+b%26c");
    }

    #[test]
    fn help_lists_every_tool() {
        let value: serde_json::Value = serde_json::from_str(&help_json(None)).unwrap();
        let tools = value.get("tools").and_then(|v| v.as_array()).unwrap();
        assert_eq!(tools.len(), 49);
    }

    #[test]
    fn wait_clamps_to_bounds_and_defaults() {
        assert_eq!(clamp_wait_ms(None, None), (10_000, 250));
        assert_eq!(clamp_wait_ms(Some(1), Some(1)), (100, 50));
        assert_eq!(clamp_wait_ms(Some(999_999), Some(999_999)), (30_000, 1_000));
        assert_eq!(clamp_wait_ms(Some(5_000), Some(100)), (5_000, 100));
    }

    #[test]
    fn wait_matches_title_or_text_case_insensitively() {
        let raw = r#"{"title":"Inbox (2)","url":"https://example.test/inbox","text":"Hello world"}"#;
        assert!(page_text_matches(raw, "hello"));
        assert!(page_text_matches(raw, "INBOX"));
        assert!(!page_text_matches(raw, "goodbye"));
        // URL alone is not part of the haystack.
        assert!(!page_text_matches(raw, "example.test"));
        assert!(!page_text_matches(raw, "  "));
        let (title, url) = page_text_title_url(raw);
        assert_eq!(title, "Inbox (2)");
        assert_eq!(url, "https://example.test/inbox");
        // Non-JSON payloads fall back to raw substring matching.
        assert!(page_text_matches("plain body text", "BODY"));
    }

    #[test]
    fn shared_paths_stay_inside_root() {
        let root = Path::new("C:/temp/shared");
        assert!(resolve_within(root, "notes/a.txt").is_ok());
        assert!(resolve_within(root, "").is_ok());
        assert!(resolve_within(root, "../secret.txt").is_err());
        assert!(resolve_within(root, "C:/Windows/system.ini").is_err());
        assert!(resolve_within(root, "a/../../b").is_err());
    }
}

pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let service = BrowserService.serve(stdio()).await?;
    // A stdio client disconnect is normal when OpenCode reloads tools.
    // Do not turn it into a non-zero process exit (reported as code 255).
    let _ = service.waiting().await;
    Ok(())
}
