//! GUI shell: embedded OpenCode terminal, browser toolbar, multi-tab page area,
//! right-edge tab strip, draggable splitter, and a virtual agent cursor.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::{Arc, Mutex};

use tao::dpi::LogicalSize as TaoLogicalSize;
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use url::Url;
use wry::dpi::{LogicalPosition, LogicalSize, Position, Size};
use wry::DragDropEvent;
use wry::WebContext;
use wry::WebViewBuilder;

/// Target for a verify click: an exact layout element or a viewport-relative
/// physical point (screen minus viewport origin, like the password check).
enum VerifyTarget {
    Index(usize),
    Point(i32, i32),
}

fn urlencoding(s: &str) -> String {
    let mut out = String::new();
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char)
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> wry::Rect {
    wry::Rect {
        position: Position::Logical(LogicalPosition::new(x as f64, y as f64)),
        size: Size::Logical(LogicalSize::new(w as f64, h as f64)),
    }
}

/// Normalize a user- or agent-supplied destination into a URL. Any scheme is
/// accepted (file, data, mailto, about, custom); bare hosts get `https://`.
/// An empty destination is the only thing rejected. Shared by the toolbar and
/// the MCP navigation tools so there is a single validation path.
fn navigation_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // RFC-style opaque schemes (myapp:open, javascript:, intent:) are passed
    // through. A host:port or ordinary host is not a scheme and gets https://.
    let has_scheme = trimmed.contains("://")
        || trimmed
            .find(':')
            .map(|i| {
                let scheme = &trimmed[..i];
                let rest = &trimmed[i + 1..];
                !scheme.is_empty()
                    && scheme.chars().next().unwrap().is_ascii_alphabetic()
                    && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                    && !scheme.contains('.')
                    && !rest.chars().all(|c| c.is_ascii_digit())
            })
            .unwrap_or(false);
    let candidate = if has_scheme {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    Url::parse(&candidate).ok().map(|u| u.to_string())
}

const WINDOW_W: i32 = 1600;
const WINDOW_H: i32 = 900;
const MIN_WINDOW_W: u32 = 1100;
const MIN_WINDOW_H: u32 = 680;
const TERMINAL_W: i32 = 500;
const DIVIDER_W: i32 = 8;
const RAIL_W: i32 = 28;
const MAX_TERM_BUFFER: usize = 1_000_000;
const TAB_H: i32 = 40;
const MIN_TERM: i32 = 240;
const TOOLBAR_H: i32 = 44;

fn project_dir() -> PathBuf {
    // Runtime resources live beside the executable: <root>/target/release/agent-browser.exe
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().and_then(|a| a.parent()).and_then(|b| b.parent()).map(|c| c.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Give the process its own taskbar identity and load assets/app.ico as the
/// window icon. Without an explicit AppUserModelID Windows may group the
/// window under the launcher (powershell.exe) and show a generic icon.
///
/// Returns the identity that was applied, so it can be verified.
fn apply_app_identity() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::{
            GetCurrentProcessExplicitAppUserModelID, SetCurrentProcessExplicitAppUserModelID,
        };
        const AUMID: &str = "Shuash11.AgentBrowser";
        let wide_aumid: Vec<u16> = AUMID.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            // S_OK is 0. Any other result means the identity was refused.
            if SetCurrentProcessExplicitAppUserModelID(wide_aumid.as_ptr()) != 0 {
                return None;
            }
        }

        // Read the identity back, so the value is proven rather than assumed.
        // The API hands back a pointer to a NUL-terminated wide string that
        // the caller must free.
        let mut app_id: *mut u16 = std::ptr::null_mut();
        unsafe {
            if GetCurrentProcessExplicitAppUserModelID(&mut app_id) != 0 {
                return None;
            }
        }
        if app_id.is_null() {
            return None;
        }
        let text = unsafe {
            let mut length = 0usize;
            while *app_id.add(length) != 0 {
                length += 1;
            }
            let owned = std::slice::from_raw_parts(app_id, length).to_vec();
            windows_sys::Win32::System::Com::CoTaskMemFree(app_id as *const std::ffi::c_void);
            String::from_utf16_lossy(&owned)
        };
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Load assets/app.ico (beside the executable) into a tao window icon.
/// Returns None silently when the file is missing — the app still runs with
/// the system default icon.
fn load_app_icon() -> Option<tao::window::Icon> {
    let path = project_dir().join("assets").join("app.ico");
    let (rgba, w, h) = decode_icon_rgba(&path)?;
    tao::window::Icon::from_rgba(rgba, w, h).ok()
}

/// Decode an icon file into raw RGBA pixels and its dimensions.
///
/// The format is guessed from the file contents rather than the extension, so
/// the multi-size assets/app.ico is decoded by its real ICO header. Returns
/// None when the file cannot be read or decoded.
fn decode_icon_rgba(path: &Path) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::io::Reader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((rgba.into_raw(), w, h))
}

fn agent_cursor_js(fx: f64, fy: f64) -> String {
    format!(
        r#"(function(){{
var c=window.__abCursor;
if(!c){{c=document.createElement('div');c.id='__abCursor';
c.style.cssText='position:fixed;z-index:2147483647;width:18px;height:18px;border:2px solid #4dd8ff;border-radius:50%;box-shadow:0 0 0 5px rgba(77,216,255,.14),0 4px 14px rgba(0,0,0,.45);pointer-events:none;transform:translate(-50%,-50%);';
document.documentElement.appendChild(c);window.__abCursor=c;}}
c.style.left=({fx}*window.innerWidth)+'px';c.style.top=({fy}*window.innerHeight)+'px';
var s=document.getElementById('__abHide');
if(!s){{s=document.createElement('style');s.id='__abHide';s.textContent='*{{cursor:none !important}}';document.documentElement.appendChild(s);}}
clearTimeout(window.__abHideTimer);
window.__abHideTimer=setTimeout(function(){{
if(s.parentNode)s.parentNode.removeChild(s);
if(c.parentNode)c.parentNode.removeChild(c);
window.__abCursor=null;
}},900);
}})()"#
    )
}

#[derive(Clone, serde::Serialize)]
struct LayoutEntry {
    id: String,
    tag: String,
    role: String,
    input_type: String,
    label: String,
    /// Screen (physical display) coordinates; kept for compatibility.
    sx: i32,
    sy: i32,
    /// Explicit screen-space aliases (same values as sx/sy).
    screen_x: i32,
    screen_y: i32,
    /// Page/CSS pixel coordinates from getBoundingClientRect.
    page_x: i32,
    page_y: i32,
    w: i32,
    h: i32,
}

#[derive(Default)]
struct LayoutCache {
    tab: usize,
    url: String,
    entries: Vec<LayoutEntry>,
    dirty: bool,
}

fn layout_json(cache: &LayoutCache) -> String {
    serde_json::json!({
        "tab": cache.tab,
        "url": cache.url,
        "count": cache.entries.len(),
        "elements": cache.entries,
    })
    .to_string()
}

fn tab_snapshot(
    titles: &[String],
    urls: &[String],
    closed: &[bool],
    active: usize,
) -> Vec<crate::protocol::TabInfo> {
    (0..titles.len().min(urls.len()).min(closed.len()))
        .filter(|index| !closed[*index])
        .map(|index| crate::protocol::TabInfo {
            index,
            title: titles[index].clone(),
            url: urls[index].clone(),
            active: index == active,
        })
        .collect()
}

struct TerminalTab {
    session_id: usize,
    title: String,
    session: crate::terminal::TerminalSession,
    /// Everything this terminal has printed, bounded by `MAX_TERM_BUFFER`.
    /// The panel shows one terminal at a time in a single shared xterm, so
    /// each session keeps its own history here and it is replayed when the
    /// user switches back. Without this, switching terminals wiped the
    /// visible output of the terminal being left behind.
    scrollback: String,
}

fn terminal_tabs_json(tabs: &[TerminalTab], active_id: usize) -> String {
    let entries: Vec<serde_json::Value> = tabs.iter().map(|tab| {
        serde_json::json!({
            "index": tab.session_id,
            "title": tab.title,
            "active": tab.session_id == active_id,
            "closable": tabs.len() > 1,
        })
    }).collect();
    serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string())
}

#[cfg(test)]
fn terminal_tab_entries(titles: &[String], active: usize) -> String {
    let entries: Vec<serde_json::Value> = titles.iter().enumerate().map(|(i, title)| {
        serde_json::json!({
            "index": i,
            "title": title,
            "active": i == active,
            "closable": titles.len() > 1,
        })
    }).collect();
    serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string())
}

fn char_boundary_at(value: &str, index: usize) -> usize {
    let mut boundary = index.min(value.len());
    while boundary > 0 && !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
}

fn append_bounded_buffer(buffer: &mut String, data: &str) {
    let overflow = buffer.len() + data.len();
    if overflow <= MAX_TERM_BUFFER {
        buffer.push_str(data);
        return;
    }
    let drop_at = overflow - MAX_TERM_BUFFER;
    let existing = buffer.len();
    if drop_at < existing {
        let boundary = char_boundary_at(buffer, drop_at);
        buffer.drain(..boundary);
        let remaining = MAX_TERM_BUFFER.saturating_sub(buffer.len());
        if remaining < data.len() {
            let from = char_boundary_at(data, data.len() - remaining);
            buffer.push_str(&data[from..]);
        } else {
            buffer.push_str(data);
        }
    } else {
        buffer.clear();
        let from = char_boundary_at(data, drop_at.saturating_sub(existing));
        buffer.push_str(&data[from..]);
    }
    if buffer.len() > MAX_TERM_BUFFER {
        let boundary = char_boundary_at(buffer, MAX_TERM_BUFFER);
        buffer.truncate(boundary);
    }
}

fn append_terminal_output(tab: &mut TerminalTab, data: &str) {
    append_bounded_buffer(&mut tab.scrollback, data);
}

/// The ordered scripts that repaint the terminal panel for one session.
///
/// The strip is rebuilt from scratch on every change, which removes the
/// button the user just pressed and drops DOM focus onto `<body>` — the
/// terminal then stopped receiving keystrokes. The last call hands focus
/// back to xterm so typing always reaches the shell.
fn terminal_view_calls(tabs_json: &str, scrollback: &str) -> Vec<String> {
    let mut calls = vec![
        "window.__termClear && window.__termClear()".to_string(),
        format!("window.__setTerminalTabs({tabs_json})"),
    ];
    if let Ok(js) = serde_json::to_string(scrollback) {
        calls.push(format!("window.__termWrite({js})"));
    }
    calls.push("window.__fit && window.__fit()".to_string());
    calls.push("window.__termFocus && window.__termFocus()".to_string());
    calls
}

/// Repaint the shared terminal panel for `active_id`, restoring that
/// terminal's scrollback and giving the terminal keyboard focus.
fn repaint_terminal(
    terminal: &wry::WebView,
    tabs: &[TerminalTab],
    active_id: usize,
    scrollback: &str,
) {
    for call in terminal_view_calls(&terminal_tabs_json(tabs, active_id), scrollback) {
        let _ = terminal.evaluate_script(&call);
    }
}

fn screen_dimensions(width: f64, height: f64, rx: f64, ry: f64) -> (i32, i32) {
    ((width * rx).round() as i32, (height * ry).round() as i32)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn valid_update_choice(value: &str) -> bool {
    matches!(value, "install" | "later" | "skip" | "close")
}

fn window_command(action: &str) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsZoomed, ShowWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
    };
    let title = wide(crate::control::WINDOW_TITLE);
    unsafe {
        let hwnd: HWND = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd.is_null() { return; }
        match action {
            "minimize" => { ShowWindow(hwnd, SW_MINIMIZE); }
            "maximize" => {
                if IsZoomed(hwnd) != 0 { ShowWindow(hwnd, SW_RESTORE); }
                else { ShowWindow(hwnd, SW_MAXIMIZE); }
            }
            _ => {}
        }
    }
}

fn serve_abterm(assets: &Path, request: &wry::http::Request<Vec<u8>>) -> wry::http::Response<std::borrow::Cow<'static, [u8]>> {
    let path = request.uri().path();
    let (file, mime): (&str, &str) = if let Some(name) = path.strip_prefix("/icons/") {
        let safe = name.rsplit('/').next().unwrap_or("");
        if safe.contains("..") || !safe.ends_with(".svg") {
            ("index.html", "text/html")
        } else {
            let owned: &'static str = Box::leak(format!("../icons/{safe}").into_boxed_str());
            (owned, "image/svg+xml")
        }
    } else {
        match path {
            "/xterm.min.js" => ("xterm.min.js", "application/javascript"),
            "/xterm.min.css" => ("xterm.min.css", "text/css"),
            "/addon-fit.min.js" => ("addon-fit.min.js", "application/javascript"),
            "/divider.html" => ("divider.html", "text/html"),
            "/rail.html" => ("rail.html", "text/html"),
            "/toolbar.html" => ("toolbar.html", "text/html"),
            "/newtab.html" => ("newtab.html", "text/html"),
            "/settings.html" => ("settings.html", "text/html"),
            "/tabs.html" => ("tabs.html", "text/html"),
            "/model.html" => ("model.html", "text/html"),
            "/icons.css" => ("icons.css", "text/css"),
            "/theme.css" => ("theme.css", "text/css"),
            _ => ("index.html", "text/html"),
        }
    };
    let bytes = std::fs::read(assets.join(file)).unwrap_or_default();
    wry::http::Response::builder()
        .header("content-type", mime)
        .header("cache-control", "no-store")
        .body(std::borrow::Cow::Owned(bytes))
        .unwrap()
}

/// Harness-owned regions the agent must not click even when outside-viewport
/// coordinates are enabled: terminal, window header, tab strip, model panel.
fn harness_chrome_rects(
    dock: &str,
    term_size: i32,
    win_w: i32,
    win_h: i32,
    model_size: i32,
    origin: tao::dpi::PhysicalPosition<i32>,
    scale: f64,
) -> Vec<crate::protocol::Viewport> {
    let ph = |v: i32| (v as f64 * scale) as i32;
    let ox = origin.x;
    let oy = origin.y;
    let mut rects = vec![
        // window header (traffic lights, Updates, + Model, Dock)
        crate::protocol::Viewport { x: ox, y: oy, width: ph(win_w), height: ph(36) },
        // tab strip (now a horizontal bar across the top of the page area)
        crate::protocol::Viewport {
            x: ox, y: oy, width: ph(win_w), height: ph(TAB_H),
        },
    ];
    if dock == "left" {
        rects.push(crate::protocol::Viewport {
            x: ox, y: oy, width: ph(term_size), height: ph(win_h),
        });
        if model_size > 0 {
            rects.push(crate::protocol::Viewport {
                x: ox, y: oy + ph(win_h - model_size),
                width: ph(term_size), height: ph(model_size),
            });
        }
    } else {
        rects.push(crate::protocol::Viewport {
            x: ox, y: oy + ph(win_h - term_size),
            width: ph(win_w), height: ph(term_size),
        });
        if model_size > 0 {
            rects.push(crate::protocol::Viewport {
                x: ox + ph(win_w - model_size), y: oy + ph(win_h - term_size),
                width: ph(model_size), height: ph(term_size),
            });
        }
    }
    rects
}

/// Parse a page-elements scan and return only the coordinates for one stable
/// ID. Keeps ID resolution responses tiny compared with the full layout JSON.
fn resolve_id_from_scan(text: &str, viewport: &crate::protocol::Viewport, id: &str) -> Option<(i32, i32)> {
    let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
    if let serde_json::Value::String(s) = value {
        value = serde_json::from_str(&s).ok()?;
    }
    let inner_w = value.get("innerWidth").and_then(|v| v.as_f64()).unwrap_or(1.0);
    let inner_h = value.get("innerHeight").and_then(|v| v.as_f64()).unwrap_or(1.0);
    let rx = viewport.width as f64 / inner_w.max(1.0);
    let ry = viewport.height as f64 / inner_h.max(1.0);
    let element = value.get("elements")?.as_array()?.iter().enumerate()
        .find(|(i, _)| format!("e{}", i + 1) == id)
        .map(|(_, e)| e)?;
    let x = element.get("x")?.as_f64()?;
    let y = element.get("y")?.as_f64()?;
    Some((viewport.x + (x * rx) as i32, viewport.y + (y * ry) as i32))
}

fn push_model_status(panel: &wry::WebView, model: &crate::local_model::LocalModel) {
    if let Ok(js) = serde_json::to_string(&model.status()) {
        let _ = panel.evaluate_script(&format!("window.__setModelStatus({js})"));
    }
}

/// Files view data, resolved through the same sandbox as the MCP file tools.
fn files_list_json(rel: &str) -> String {
    let root = crate::mcp::shared_root();
    if let Err(e) = fs::create_dir_all(&root) {
        return serde_json::json!({ "error": format!("shared folder unavailable: {e}"), "entries": [] }).to_string();
    }
    let target = match crate::mcp::resolve_within(&root, rel) {
        Ok(path) => path,
        Err(e) => return serde_json::json!({ "error": e, "entries": [] }).to_string(),
    };
    let mut entries = Vec::new();
    match fs::read_dir(&target) {
        Ok(read) => {
            for entry in read.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let meta = entry.metadata().ok();
                let dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                entries.push(serde_json::json!({
                    "name": name,
                    "path": if rel.is_empty() { name } else { format!("{rel}/{name}") },
                    "kind": if dir { "dir" } else { "file" },
                    "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                }));
            }
        }
        Err(e) => {
            return serde_json::json!({ "error": format!("cannot list: {e}"), "entries": [] }).to_string();
        }
    }
    entries.sort_by(|a, b| a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or("")));
    serde_json::json!({ "path": target.to_string_lossy(), "entries": entries }).to_string()
}

fn files_read_json(rel: &str) -> String {
    let root = crate::mcp::shared_root();
    let target = match crate::mcp::resolve_within(&root, rel) {
        Ok(path) => path,
        Err(e) => return serde_json::json!({ "error": e }).to_string(),
    };
    let size = match fs::metadata(&target).map(|m| m.len()) {
        Ok(size) => size,
        Err(e) => return serde_json::json!({ "error": format!("cannot read: {e}") }).to_string(),
    };
    let file_url = Url::from_file_path(&target)
        .map(|u| u.to_string())
        .unwrap_or_default();
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_image = matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif");
    if is_image {
        if size > crate::mcp::MAX_SHARED_BYTES {
            return serde_json::json!({
                "error": "image too large for preview (max 2 MB) — use Open in panel",
                "path": rel,
                "size": size,
                "file_url": file_url,
            })
            .to_string();
        }
        return match fs::read(&target) {
            Ok(bytes) => serde_json::json!({
                "path": rel,
                "size": size,
                "image_data": format!("data:{};base64,{}", mime_for_path(&target), b64_encode(&bytes)),
                "file_url": file_url,
            })
            .to_string(),
            Err(e) => serde_json::json!({
                "error": format!("cannot read: {e}"),
                "path": rel,
                "size": size,
                "file_url": file_url,
            })
            .to_string(),
        };
    }
    if size > crate::mcp::MAX_SHARED_BYTES {
        return serde_json::json!({ "error": "file too large (max 2 MB)" }).to_string();
    }
    match fs::read_to_string(&target) {
        Ok(text) => {
            serde_json::json!({ "path": rel, "size": size, "text": text, "file_url": file_url }).to_string()
        }
        Err(e) => {
            let reason = if e.kind() == std::io::ErrorKind::PermissionDenied {
                "the file is locked by another app; close it and retry"
            } else if e.kind() == std::io::ErrorKind::InvalidData {
                "preview shows text only — the file itself imported fine"
            } else {
                "preview unavailable"
            };
            serde_json::json!({
                "error": reason,
                "resolved": target.to_string_lossy(),
                "size": size,
                "file_url": file_url,
            })
            .to_string()
        }
    }
}

/// Copy OS-dropped files or folder trees into the shared folder. Only regular
/// files are copied; symlinks are skipped and each file is capped at 2 MB.
fn files_import_json(paths: &[PathBuf]) -> String {
    let root = crate::mcp::shared_root();
    if let Err(e) = fs::create_dir_all(&root) {
        return serde_json::json!({ "error": format!("shared folder unavailable: {e}") }).to_string();
    }
    let mut added = 0usize;
    let mut errors: Vec<String> = Vec::new();

    fn safe_name(name: &str) -> bool {
        !name.is_empty() && name.len() <= 200 && !name.contains('/')
            && !name.contains('\\') && !name.contains("..")
    }

    fn copy_file(src: &Path, root: &Path, rel: &str, added: &mut usize, errors: &mut Vec<String>) {
        let size = match fs::metadata(src).map(|m| m.len()) {
            Ok(size) => size,
            Err(e) => { errors.push(format!("{}: {e}", src.display())); return; }
        };
        if size > crate::mcp::MAX_SHARED_BYTES {
            errors.push(format!("{}: too large (max 2 MB)", src.display()));
            return;
        }
        let target = match crate::mcp::resolve_within(root, rel) {
            Ok(path) => path,
            Err(e) => { errors.push(format!("{rel}: {e}")); return; }
        };
        if let Some(parent) = target.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                errors.push(format!("{rel}: {e}"));
                return;
            }
        }
        match fs::copy(src, &target) {
            Ok(_) => *added += 1,
            Err(e) => errors.push(format!("{rel}: {e}")),
        }
    }

    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        if !safe_name(&name) {
            errors.push(format!("{name}: invalid name"));
            continue;
        }
        if path.is_dir() {
            let mut stack: Vec<(PathBuf, String, usize)> = vec![(path.clone(), name.clone(), 0)];
            while let Some((dir, prefix, depth)) = stack.pop() {
                if depth > 8 { errors.push(format!("{prefix}: folder too deep")); continue; }
                let Ok(read) = fs::read_dir(&dir) else { continue };
                for entry in read.flatten() {
                    let Ok(kind) = entry.file_type() else { continue };
                    let child = entry.file_name().to_string_lossy().to_string();
                    if !safe_name(&child) || kind.is_symlink() { continue; }
                    let rel = format!("{prefix}/{child}");
                    if kind.is_dir() { stack.push((entry.path(), rel, depth + 1)); }
                    else if kind.is_file() { copy_file(&entry.path(), &root, &rel, &mut added, &mut errors); }
                }
            }
        } else if path.is_file() {
            copy_file(path, &root, &name, &mut added, &mut errors);
        } else {
            errors.push(format!("{name}: unsupported item"));
        }
    }

    let mut result: serde_json::Value = serde_json::from_str(&files_list_json(""))
        .unwrap_or_else(|_| serde_json::json!({ "entries": [] }));
    result["status"] = serde_json::json!(format!("Added {added} file(s)"));
    if !errors.is_empty() {
        result["error"] = serde_json::json!(errors.join("; "));
    }
    result.to_string()
}

/// Save a file dropped into the drawer. Only a plain file name is accepted;
/// nested or absolute paths cannot smuggle files outside the shared folder.
fn files_save_json(payload: &str) -> String {
    let parsed: serde_json::Value = match serde_json::from_str(payload) {
        Ok(value) => value,
        Err(_) => return serde_json::json!({ "error": "invalid drop payload" }).to_string(),
    };
    let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if name.is_empty() || name.len() > 200
        || name.contains('/') || name.contains('\\') || name.contains("..")
    {
        return serde_json::json!({ "error": "file name must be plain (no folders)" }).to_string();
    }
    let bytes: Vec<u8> = if let Some(data_url) = parsed.get("data_url").and_then(|v| v.as_str()) {
        let Some((_, b64)) = data_url.split_once(',') else {
            return serde_json::json!({ "error": "invalid image data" }).to_string();
        };
        match b64_decode(b64) {
            Some(bytes) => bytes,
            None => return serde_json::json!({ "error": "invalid image data" }).to_string(),
        }
    } else {
        parsed.get("text").and_then(|v| v.as_str()).unwrap_or("").as_bytes().to_vec()
    };
    if bytes.len() as u64 > crate::mcp::MAX_SHARED_BYTES {
        return serde_json::json!({ "error": "file too large (max 2 MB)" }).to_string();
    }
    let root = crate::mcp::shared_root();
    let target = match crate::mcp::resolve_within(&root, name) {
        Ok(path) => path,
        Err(e) => return serde_json::json!({ "error": e }).to_string(),
    };
    let tmp = target.with_extension(format!("tmp-{}", std::process::id()));
    if let Err(e) = fs::write(&tmp, &bytes) {
        return serde_json::json!({ "error": format!("save failed: {e}") }).to_string();
    }
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        return serde_json::json!({ "error": format!("finalize failed: {e}") }).to_string();
    }
    files_list_json("")
}

#[allow(clippy::too_many_arguments)]
fn build_tab(
    context: &mut WebContext,
    window: &tao::window::Window,
    url: &str,
    index: usize,
    browser_proxy: tao::event_loop::EventLoopProxy<crate::ipc::UserEvent>,
    tab_ipc_proxy: tao::event_loop::EventLoopProxy<crate::ipc::UserEvent>,
    term_dir: &PathBuf,
    downloads: &PathBuf,
    logs: &PathBuf,
) -> Result<wry::WebView, Box<dyn std::error::Error>> {
    let tab_assets = term_dir.clone();
    let dl_dir = downloads.clone();
    let lg_dir = logs.clone();
    let drop_proxy = browser_proxy.clone();
    Ok(WebViewBuilder::new_with_web_context(context)
        .with_new_window_req_handler(|_url, _features| wry::NewWindowResponse::Allow)
        .with_initialization_script(SHADOW_TRACK_JS)
        .with_bounds(rect(TERMINAL_W + DIVIDER_W, TOOLBAR_H,
                WINDOW_W - TERMINAL_W - DIVIDER_W, WINDOW_H - TAB_H - TOOLBAR_H))
        .with_custom_protocol("abterm".into(), move |_id, request| {
            serve_abterm(&tab_assets, &request)
        })
        .with_url(url)
        // WebView2 replaces HTML5 drag/drop with this native hook, so OS files
        // must be captured here and copied into the shared folder by the GUI.
        .with_drag_drop_handler(move |event| {
            if let DragDropEvent::Drop { paths, .. } = event {
                let _ = drop_proxy.send_event(crate::ipc::UserEvent::FilesDropped {
                    tab: index, paths,
                });
            }
            true
        })
        .with_on_page_load_handler(move |_event, loaded| {
            let _ = browser_proxy.send_event(crate::ipc::UserEvent::PageLoaded {
                url: loaded, tab: index,
            });
        })
        .with_download_started_handler(move |_url, path| {
            let p = path;
            *p = dl_dir.join(p.file_name().unwrap_or_default());
            true
        })
        .with_download_completed_handler(move |url, path, ok| {
            let line = format!("{}\n", serde_json::json!({
                "url": url,
                "path": path.as_ref().map(|p| p.to_string_lossy().to_string()),
                "ok": ok,
            }));
            let _ = fs::OpenOptions::new().create(true).append(true)
                .open(lg_dir.join("downloads.jsonl"))
                .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
        })
        .with_ipc_handler(move |request| {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(request.body()) {
                let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if kind == "layout_changed" {
                    let _ = tab_ipc_proxy.send_event(crate::ipc::UserEvent::LayoutDirty);
                    return;
                }
                // Page messages carry their payload in "url" (navigate, custom
                // source) or "value" (settings_save). Prefer "value" when present.
                let value = msg.get("value").and_then(|v| v.as_str()).map(|s| s.to_string())
                    .or_else(|| msg.get("url").and_then(|v| v.as_str()).map(|s| s.to_string()));
                let _ = tab_ipc_proxy.send_event(crate::ipc::UserEvent::BrowserAction {
                    kind, value, tab: Some(index),
                });
            }
        })
        .build_as_child(window)?)
}

/// JS that clicks one element from the same filtered set used by the layout
/// cache, by its stable index. No OS cursor movement, no coordinate math.
/// Focus is set explicitly: a synthetic `.click()` alone does not focus a
/// contenteditable (e.g. Google Flow's prompt editor), so the following type
/// would go to `body` and silently disappear.
pub fn dom_click_js(index: usize) -> String {
    format!(
        "(function(){{var out=[];var els=document.querySelectorAll(\
         'a,button,input,textarea,select,[role=button],[role=link],[role=textbox],[onclick],\
         [contenteditable=\"true\"],div[role=\"textbox\"],[draggable=\"true\"],[role=\"slider\"]');\
         for(var i=0;i<els.length;i++){{var e=els[i];var r=e.getBoundingClientRect();\
         if(r.width<2||r.height<2||r.bottom<0||r.top>window.innerHeight)continue;\
         var s=getComputedStyle(e);if(s.visibility==='hidden'||s.display==='none'||s.opacity==='0')continue;\
         out.push(e);}}var t=out[{index}];if(!t)return JSON.stringify({{ok:false,focused:false}});\
         try{{if(t.isContentEditable){{t.focus();var sel=window.getSelection();\
         if(sel){{var range=document.createRange();range.selectNodeContents(t);\
         range.collapse(false);sel.removeAllRanges();sel.addRange(range);}}}}\
         else if(typeof t.focus==='function'){{try{{t.focus({{preventScroll:true}});}}\
         catch(e){{t.focus();}}}}}}catch(e){{}}\
         t.click();var focused=document.activeElement===t||t.contains(document.activeElement);\
         return JSON.stringify({{ok:true,focused:focused,editable:!!t.isContentEditable}});}})()"
    )
}

/// The layout cache's filtered element set, as an IIFE expression. Drags,
/// verify clicks, and scroll-to resolve layout IDs through THIS set so their
/// indices match browser_layout exactly (same visibility/size filter).
const FILTERED_SET_JS: &str = "(function(){var out=[];\
var els=document.querySelectorAll('a,button,input,textarea,select,[role=button],[role=link],[role=textbox],[onclick],[contenteditable=\"true\"],div[role=\"textbox\"],[draggable=\"true\"],[role=slider]');\
for(var i=0;i<els.length;i++){var e=els[i];var r=e.getBoundingClientRect();\
if(r.width<2||r.height<2||r.bottom<0||r.top>window.innerHeight)continue;\
var s=getComputedStyle(e);if(s.visibility==='hidden'||s.display==='none'||s.opacity==='0')continue;\
out.push(e);}return out;})()";

/// In-page fingerprint used by verify clicks: URL, interactive-element count,
/// body text length, and scroll offsets. Any change flips `changed` to true.
const FINGERPRINT_JS: &str = "function(){try{return JSON.stringify([location.href,\
document.querySelectorAll('a,button,input,textarea,select,[role=button],[role=link],[role=textbox]').length,\
(document.body&&document.body.innerText?document.body.innerText.length:0),\
Math.round(window.scrollX),Math.round(window.scrollY)]);}catch(e){return 'fp_err';}}";

/// Click one element (by layout index) or the element at a viewport-relative
/// physical point, then compare a page fingerprint immediately after the
/// click. Detects the click's synchronous page reactions (button handlers,
/// toggles, status text); for delayed async effects use browser_layout or a
/// screenshot. Refuses password fields, iframes, and closed shadow hosts.
pub fn dom_click_verify_js(index: Option<usize>, rel_x: i32, rel_y: i32) -> String {
    let target = match index {
        Some(i) => format!("var t={set}[{i}];", set = FILTERED_SET_JS, i = i),
        None => format!(
            "var d0=window.devicePixelRatio||1;\
             var t=document.elementFromPoint({x}/d0,{y}/d0);",
            x = rel_x,
            y = rel_y
        ),
    };
    format!(
        r#"(function(){{
var __result;
try{{
{target}
var d=window.devicePixelRatio||1,D=window.__abDom;
function probe(e){{if(!e)return true;var t=D?D.tag(e):e.tagName;var sh=D?D.shadow(e):e.shadowRoot;if(t==='IFRAME'||sh)return true;if(D?D.closed(e):!!(window.__abClosedHosts&&window.__abClosedHosts.has(e)))return true;return false;}}
function isPw(e){{if(!e)return false;try{{return !!(D?D.closest.call(e,'input[type=password]'):(e.closest&&e.closest('input[type=password]')));}}catch(x){{return false;}}}}
function tagOf(e){{try{{return D&&D.tag?D.tag(e):e.tagName;}}catch(x){{return e.tagName;}}}}
function typeOf(e){{try{{return String(D&&D.type?D.type(e):e.type).toLowerCase();}}catch(x){{return String(e.type||'').toLowerCase();}}}}
function kindOf(e){{if(!e)return 'other';var t=String(tagOf(e)||'').toUpperCase();
if(t==='A')return 'link';
if(e.getAttribute&&e.getAttribute('role')==='link')return 'link';
if(t==='BUTTON'){{var bt=typeOf(e);if(bt==='submit')return 'submit';if(bt==='')return String(e.type||'submit')==='submit'?'submit':'other';return 'other';}}
if(t==='INPUT'){{var it=typeOf(e);if(it==='submit'||it==='image')return 'submit';}}
if(e.closest){{try{{if(e.closest('button[type=submit],input[type=submit],input[type=image]'))return 'submit';}}catch(x){{}}}}
return 'other';}}
if(!t)return JSON.stringify({{ok:false,reason:'element_not_found'}});
if(probe(t)||isPw(t))return JSON.stringify({{ok:false,reason:'password_field'}});
var fp={fp};
var before=fp();
try{{if(t.isContentEditable){{t.focus();}}else if(typeof t.focus==='function'){{t.focus({{preventScroll:true}});}}}}catch(e){{}}
t.click();
var after=fp();
__result=JSON.stringify({{ok:true,changed:after!==before,kind:kindOf(t),fp_before:before}});
}}catch(e){{__result=JSON.stringify({{ok:false,reason:'js_error',message:String(e&&e.message||e)}});}}
return __result;
}})()"#,
        fp = FINGERPRINT_JS,
    )
}

/// Synthetic in-page drag. Element mode drags between the centres of two
/// layout elements; coordinate mode drags between two CSS page points. Uses
/// the HTML5 DnD event sequence (with a real DataTransfer) when the source is
/// draggable, otherwise an interpolated pointer/mouse down-move-up sequence.
/// Refuses password fields at either endpoint, iframes, closed shadow hosts.
pub fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | (b[2] as u32);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let mut vals = [0u32; 4];
        let mut pad = 0usize;
        for (i, &c) in chunk.iter().enumerate() {
            if c == b'=' {
                pad += 1;
                vals[i] = 0;
            } else {
                if pad > 0 {
                    return None;
                }
                vals[i] = val(c)?;
            }
        }
        let n = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

pub fn mime_for_path(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("txt") => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Attach local files (name, mime, base64) to a file input in-page via
/// DataTransfer, then fire input+change like a real picker selection.
pub fn upload_files_js(selector: &str, files: &[(String, String, String)]) -> String {
    let meta: Vec<serde_json::Value> = files
        .iter()
        .map(|(n, m, b)| serde_json::json!({"name": n, "mime": m, "b64": b}))
        .collect();
    format!(
        r#"(function(){{try{{var inp=document.querySelector({sel});if(!inp)return JSON.stringify({{ok:false,error:"file input not found: "+{sel}}});var meta={meta};var dt=new DataTransfer();for(var i=0;i<meta.length;i++){{var bin=atob(meta[i].b64);var bytes=new Uint8Array(bin.length);for(var j=0;j<bin.length;j++)bytes[j]=bin.charCodeAt(j);dt.items.add(new File([bytes],meta[i].name,{{type:meta[i].mime}}));}}inp.files=dt.files;inp.dispatchEvent(new Event('input',{{bubbles:true}}));inp.dispatchEvent(new Event('change',{{bubbles:true}}));return JSON.stringify({{ok:true,files:inp.files.length,names:Array.from(inp.files).map(function(f){{return f.name+":"+f.size;}})}});}}catch(e){{return JSON.stringify({{ok:false,error:String(e)}});}}}})()"#,
        sel = serde_json::to_string(selector).unwrap_or_else(|_| "\"input[type=file]\"".into()),
        meta = serde_json::to_string(&meta).unwrap_or_else(|_| "[]".into())
    )
}

/// Indices bulk-close may act on: open agent-origin tabs, but never every
/// open tab — if all open tabs are agent tabs, keep the first one open.
pub fn agent_close_indices(closed: &[bool], agent_origin: &[bool]) -> Vec<usize> {
    let open_agent: Vec<usize> = (0..closed.len())
        .filter(|&i| !closed[i] && agent_origin.get(i).copied().unwrap_or(false))
        .collect();
    let open_count = closed.iter().filter(|c| !**c).count();
    if !open_agent.is_empty() && open_agent.len() >= open_count {
        open_agent[1..].to_vec()
    } else {
        open_agent
    }
}

pub fn dom_drag_js(
    from_idx: Option<usize>,
    to_idx: Option<usize>,
    steps: u32,
    coords: Option<(f64, f64, f64, f64)>,
) -> String {
    let resolve = match (from_idx, to_idx, coords) {
        (Some(f), Some(t), _) => format!(
            "var els={set};var a=els[{f}];var b=els[{t}];\
             if(!a||!b)return JSON.stringify({{ok:false,reason:'element_not_found'}});",
            set = FILTERED_SET_JS,
            f = f,
            t = t
        ),
        (None, None, Some((fx, fy, tx, ty))) => format!(
            "var a=document.elementFromPoint({fx},{fy})||document.body;\
             var b=document.elementFromPoint({tx},{ty})||document.body;\
             if(!a||!b)return JSON.stringify({{ok:false,reason:'no_element_at_point'}});",
            fx = fx,
            fy = fy,
            tx = tx,
            ty = ty
        ),
        _ => "return JSON.stringify({ok:false,reason:'invalid_arguments'});".to_string(),
    };
    let target_point = if coords.is_some() {
        "var bx=TX;var by=TY;".to_string()
    } else {
        "var rb=b.getBoundingClientRect();var bx=rb.left+rb.width/2;var by=rb.top+rb.height/2;".to_string()
    };
    let tx_literal = coords.map(|c| c.2.to_string()).unwrap_or_default();
    let ty_literal = coords.map(|c| c.3.to_string()).unwrap_or_default();
    let target_point = target_point.replace("TX", &tx_literal).replace("TY", &ty_literal);
    format!(
        r#"(function(){{
var __result;
try{{
{resolve}
var D=window.__abDom;
function probe(e){{if(!e)return true;var t=D?D.tag(e):e.tagName;var sh=D?D.shadow(e):e.shadowRoot;if(t==='IFRAME'||sh)return true;if(D?D.closed(e):!!(window.__abClosedHosts&&window.__abClosedHosts.has(e)))return true;return false;}}
function isPw(e){{if(!e)return false;try{{return !!(D?D.closest.call(e,'input[type=password]'):(e.closest&&e.closest('input[type=password]')));}}catch(x){{return false;}}}}
if(probe(a)||probe(b))return JSON.stringify({{ok:false,reason:'blocked_target'}});
if(isPw(a)||isPw(b))return JSON.stringify({{ok:false,reason:'password_field'}});
var ra=a.getBoundingClientRect();
var ax=ra.left+ra.width/2,ay=ra.top+ra.height/2;
{target_point}
var dt=null;try{{dt=new DataTransfer();}}catch(e){{}}
var draggable=(a.draggable===true||a.hasAttribute('draggable'))&&!!dt;
function fire(target,type,x,y,dragEvt){{
var C=dragEvt?(window.DragEvent||MouseEvent):(window.PointerEvent||MouseEvent);
var o={{bubbles:true,cancelable:true,view:window,clientX:x,clientY:y,button:0}};
if(dragEvt&&dt)o.dataTransfer=dt;
var e=new C(type,o);target.dispatchEvent(e);return e.defaultPrevented;
}}
var out={{ok:true,path:draggable?'html5':'pointer'}};
if(draggable){{
fire(a,'mousedown',ax,ay);
fire(a,'dragstart',ax,ay,true);
fire(b,'dragenter',bx,by,true);
out.overAccepted=fire(b,'dragover',bx,by,true);
out.dropped=fire(b,'drop',bx,by,true);
fire(a,'dragend',bx,by,true);
}}else{{
fire(a,'pointerdown',ax,ay);fire(a,'mousedown',ax,ay);
var n={steps};
for(var i=1;i<n;i++){{var x=ax+(bx-ax)*i/n,y=ay+(by-ay)*i/n;var e2=document.elementFromPoint(x,y)||a;fire(e2,'pointermove',x,y);fire(e2,'mousemove',x,y);}}
var t2=document.elementFromPoint(bx,by)||b;
fire(t2,'pointerup',bx,by);fire(t2,'mouseup',bx,by);
}}
var ra2=a.getBoundingClientRect();
out.moved=(Math.abs(ra2.left-ra.left)>1||Math.abs(ra2.top-ra.top)>1);
__result=JSON.stringify(out);
}}catch(e){{__result=JSON.stringify({{ok:false,reason:'js_error',message:String(e&&e.message||e)}});}}
return __result;
}})()"#,
        resolve = resolve,
        target_point = target_point,
        steps = steps.clamp(2, 60),
    )
}

/// Structured page state in one scan: media elements (video/canvas/img with
/// rects), open dialogs, progress/loading text, and the interactive controls.
/// Gives the agent fresh element IDs and canvas/video locations so it rarely
/// needs a screenshot.
pub fn page_state_js() -> String {
    let controls_js = page_elements_js();
    let mut js = String::from("(function(){var __r;try{var scan=JSON.parse(");
    js.push_str(&controls_js);
    js.push_str(
        r#");var out={url:location.href,title:document.title,controls:scan,media:[],dialogs:[],progress:[]};
        function rect(e){var r=e.getBoundingClientRect();return {x:Math.round(r.left),y:Math.round(r.top),w:Math.round(r.width),h:Math.round(r.height)};}
        var seen=0,imgSeen=0;
        document.querySelectorAll('video,canvas,img').forEach(function(e){
          if(seen>=12)return;var r=rect(e);if(r.w<8||r.h<8)return;seen++;
          if(e.tagName==='VIDEO'){out.media.push({tag:'video',currentTime:Math.round((e.currentTime||0)*10)/10,paused:!!e.paused,duration:isFinite(e.duration)?Math.round(e.duration*10)/10:0,rect:r});}
          else if(e.tagName==='CANVAS'){out.media.push({tag:'canvas',w:e.width,h:e.height,rect:r});}
          else{out.media.push({tag:'img',index:imgSeen,alt:(e.getAttribute('alt')||'').slice(0,80),src:(e.currentSrc||e.src||'').slice(0,200),rect:r});imgSeen++;}
        });
        document.querySelectorAll('[role=dialog],[role=alertdialog],[role=menu]').forEach(function(e){
          var r=rect(e);if(r.w<4)return;
          out.dialogs.push({text:(e.innerText||'').slice(0,300),rect:r});
        });
        (document.body?document.body.innerText:'').split('\n').forEach(function(line){
          if(out.progress.length>=6)return;
          if(/(\d+\s*%|loading|generating|processing|uploading|rendering)/i.test(line)){var t=line.trim();if(t)out.progress.push(t.slice(0,80));}
        });
        __r=JSON.stringify(out);}catch(e){__r=JSON.stringify({error:String(e&&e.message||e)});}
        return __r;})()"#,
    );
    js
}

/// Minimal base64 decoder for canvas PNG exports (no new dependency).
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits).wrapping_sub(1);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Keep downloaded image filenames inside the downloads folder.
fn safe_image_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("image.png").trim();
    let cleaned: String = base.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .take(120)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "image.png".to_string()
    } else {
        cleaned
    }
}

/// Save an in-page image by its index in the media list reported by
/// browser_page_state. Uses a synchronous canvas export so client-side
/// blob:/data: images (for example generated chat images) can be downloaded
/// even when WebView2 does not surface a normal download event.
pub fn save_image_js(index: usize, filename: &str) -> String {
    let name = serde_json::to_string(filename).unwrap_or_else(|_| "\"image.png\"".to_string());
    format!(
        r#"(function(){{try{{
var imgs=[];var all=document.querySelectorAll('video,canvas,img');
for(var i=0;i<all.length&&imgs.length<12;i++){{
  var e=all[i];var r=e.getBoundingClientRect();
  if(r.width>=8&&r.height>=8&&e.tagName==='IMG')imgs.push(e);
}}
var img=imgs[{index}];
if(!img)return JSON.stringify({{ok:false,reason:'image_not_found'}});
if(!img.complete||!img.naturalWidth)return JSON.stringify({{ok:false,reason:'image_not_loaded'}});
var c=document.createElement('canvas');c.width=img.naturalWidth;c.height=img.naturalHeight;
c.getContext('2d').drawImage(img,0,0);
var url=c.toDataURL('image/png');
return JSON.stringify({{ok:true,data:url.slice(url.indexOf(',')+1),mime:'image/png',name:{name}}});
}}catch(e){{return JSON.stringify({{ok:false,reason:'export_failed',message:String(e&&e.message||e)}});}}}})()"#,
        index = index,
        name = name,
    )
}

/// Scroll one layout element into centre view (handles nested scrollables).
pub fn scroll_to_js(index: usize) -> String {
    format!(
        r#"(function(){{
var t={set}[{i}];
if(!t)return JSON.stringify({{ok:false,reason:'element_not_found'}});
t.scrollIntoView({{block:'center',inline:'nearest'}});
var r=t.getBoundingClientRect();
return JSON.stringify({{ok:true,visible:r.top>=0&&r.bottom<=window.innerHeight}});
}})()"#,
        set = FILTERED_SET_JS,
        i = index,
    )
}

/// Fill a textbox in one page-side operation. Handles input, textarea, and
/// contenteditable (including role=textbox divs), scrolls offscreen fields
/// into view, focuses them, dispatches real input/change events so frameworks
/// observe the edit, and verifies the inserted text on that exact element.
pub fn dom_fill_js(index: Option<usize>, target: &str, text: &str) -> String {
    let idx = match index {
        Some(i) => i.to_string(),
        None => "null".into(),
    };
    let needle = serde_json::to_string(target).unwrap_or_else(|_| "\"\"".into());
    let value = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    let set = FILTERED_SET_JS;
    format!(
        "(function(){{var idx={idx},target={needle},text={value};\
         var els={set};\
         function isTb(e){{if(!e)return false;var t=String(e.tagName||'').toUpperCase();\
         if(t==='TEXTAREA')return true;\
         if(t==='INPUT'){{return String(e.getAttribute('type')||'text').toLowerCase()!=='password';}}\
         if(e.isContentEditable||e.getAttribute('contenteditable')==='true')return true;\
         return e.getAttribute('role')==='textbox';}}\
         var pick=null;\
         if(idx!==null){{pick=els[idx]||null;\
           if(pick&&!isTb(pick)){{var pt=String(pick.tagName||'').toUpperCase();\
             var pw=pt==='INPUT'&&String(pick.getAttribute('type')||'').toLowerCase()==='password';\
             return JSON.stringify({{ok:false,error:pw?'password_field':'not_a_textbox',reason:pw?'password_field':'not_a_textbox'}});}}}}\
         else{{var a=document.activeElement;\
           if(a&&isTb(a)&&els.indexOf(a)>=0){{pick=a;}}\
           var q=target.toLowerCase();\
           for(var i=0;i<els.length&&!pick;i++){{var e=els[i];\
             if(!isTb(e))continue;\
             var meta=((e.placeholder||'')+' '+(e.getAttribute('aria-label')||'')+' '+\
             (e.id||'')+' '+(e.name||'')+' '+(e.innerText||'').slice(0,40)).toLowerCase();\
             if(!q||meta.indexOf(q)>=0){{pick=e;break;}}}}}}\
         if(!pick)return JSON.stringify({{ok:false,error:'no matching textbox'}});\
         var rect=pick.getBoundingClientRect();\
         if(rect.top<0||rect.bottom>window.innerHeight||rect.width<2||rect.height<2){{try{{pick.scrollIntoView({{block:'center'}});}}catch(e){{}}}}\
         try{{pick.focus({{preventScroll:true}});}}catch(e){{try{{pick.focus();}}catch(e2){{}}}}\
         var editable=!!pick.isContentEditable||pick.getAttribute('contenteditable')==='true'||pick.getAttribute('role')==='textbox';\
         var inserted=false;\
         if(editable){{var s=window.getSelection();var r=document.createRange();\
           r.selectNodeContents(pick);r.collapse(false);if(s){{s.removeAllRanges();s.addRange(r);}}\
           try{{inserted=!!document.execCommand('insertText',false,text);}}catch(e){{}}\
           if(!inserted){{pick.textContent=(pick.textContent||'')+text;\
             try{{pick.dispatchEvent(new InputEvent('input',{{bubbles:true,data:text,inputType:'insertText'}}));}}catch(e){{}}\
             inserted=true;}}}}\
         else{{var proto=pick.tagName==='TEXTAREA'?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;\
           var setter=Object.getOwnPropertyDescriptor(proto,'value');\
           var old=String(pick.value||'');\
           if(setter&&setter.set){{setter.set.call(pick,old+text);}}else{{pick.value=old+text;}}\
           try{{pick.dispatchEvent(new Event('input',{{bubbles:true}}));pick.dispatchEvent(new Event('change',{{bubbles:true}}));}}catch(e){{}}\
           inserted=true;}}\
         var back=editable?String(pick.textContent||''):String(pick.value||'');\
         if(!back&&pick.innerText)back=String(pick.innerText);\
         function norm(s){{return String(s).replace(/\\s+/g,' ').trim();}}\
         return JSON.stringify({{ok:inserted&&norm(back).indexOf(norm(text))>=0,focused:document.activeElement===pick||pick.contains(document.activeElement),\
           editable:editable,length:back.length,scrolled:rect.top<0||rect.bottom>window.innerHeight}});}})()"
    )
}

/// JS that reads back the focused element after typing. Contenteditable
/// editors expose `textContent`, inputs expose `value`; either way a missing
/// value means the keystrokes went nowhere and the caller must see an error.
pub fn verify_type_js(text: &str) -> String {
    let needle = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "(function(){{var n={needle};var a=document.activeElement;\
         if(!a)return JSON.stringify({{ok:false,focused:false}});\
         var v=(a.value!==undefined&&a.value!==null)?String(a.value):'';\
         var t=(a.isContentEditable)?String(a.textContent||''):'';\
         return JSON.stringify({{ok:(v+t).indexOf(n)>=0,focused:true,editable:!!a.isContentEditable}});}})()"
    )
}

/// Standalone fingerprint probe (no click): used to re-check, after a
/// verify click reported no synchronous change, whether the page has since
/// reacted before any OS-mouse retry.
pub fn fingerprint_js() -> String {
    format!("({fp})()", fp = FINGERPRINT_JS)
}

/// Parse a `evaluate_script` result (WebView2 may wrap it in quotes) into a
/// JSON value. Unparseable results yield None.
pub fn script_json_value(raw: &str) -> Option<serde_json::Value> {
    let mut value = raw.trim().to_string();
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        value = value[1..value.len() - 1].replace("\\\"", "\"");
    }
    serde_json::from_str(&value).ok()
}

/// One trusted OS click at a screen point (mirrors the controller's Click
/// arm). Used only by the verify-click fallback after the in-page checks
/// proved the DOM click had no effect on a non-submit, non-link target.
fn os_mouse_click_at(x: i32, y: i32) -> bool {
    use enigo::{Button, Coordinate, Direction, Enigo, Mouse, Settings};
    let Ok(mut enigo) = Enigo::new(&Settings::default()) else { return false };
    let _ = enigo.move_mouse(x, y, Coordinate::Abs);
    std::thread::sleep(std::time::Duration::from_millis(120));
    enigo.button(Button::Left, Direction::Click).is_ok()
}

/// Parse a `evaluate_script` result (WebView2 may wrap it in quotes).
pub fn script_ok(raw: &str) -> bool {
    let mut value = raw.trim().to_string();
    if value.starts_with('"') && value.ends_with('"') {
        value = value[1..value.len() - 1].replace("\\\"", "\"");
    }
    match serde_json::from_str::<serde_json::Value>(&value) {
        Ok(serde_json::Value::Bool(ok)) => ok,
        Ok(serde_json::Value::Object(map)) => {
            map.get("ok").and_then(|v| v.as_bool()).unwrap_or(false)
        }
        _ => false,
    }
}

fn page_text_js() -> String {
    let controls_js = page_elements_js();
    let mut js = String::from("(function(){var scan=JSON.parse(");
    js.push_str(&controls_js);
    js.push_str(
        r#");var rawText='';var root=document.body;
        if(root){
          var skipped={INPUT:1,TEXTAREA:1,SELECT:1,OPTION:1,SCRIPT:1,STYLE:1,NOSCRIPT:1,TEMPLATE:1};
          var blocks={ADDRESS:1,ARTICLE:1,ASIDE:1,BLOCKQUOTE:1,DIV:1,DL:1,FIELDSET:1,FIGCAPTION:1,FIGURE:1,FOOTER:1,FORM:1,H1:1,H2:1,H3:1,H4:1,H5:1,H6:1,HEADER:1,HR:1,LI:1,MAIN:1,NAV:1,OL:1,P:1,PRE:1,SECTION:1,TABLE:1,TR:1,UL:1};
          var parts=[];
          function visible(el){
            for(var p=el;p;p=p.parentElement){
              var style=getComputedStyle(p);
              if(style.display==='none'||style.visibility==='hidden'||style.visibility==='collapse'||style.opacity==='0')return false;
            }
            return true;
          }
          function newline(){
            if(parts.length&&!String(parts[parts.length-1]).endsWith('\n'))parts.push('\n');
          }
          function walk(node){
            if(node.nodeType===3){
              if(node.parentElement&&visible(node.parentElement))parts.push(node.nodeValue||'');
              return;
            }
            if(node.nodeType!==1)return;
            var tag=node.tagName;
            if(skipped[tag]||!visible(node))return;
            if(tag==='BR'){newline();return;}
            var block=!!blocks[tag];
            if(block)newline();
            for(var child=node.firstChild;child;child=child.nextSibling)walk(child);
            if(block)newline();
          }
          walk(root);
          rawText=parts.join('').replace(/[ \t]*\n[ \t]*/g,'\n').replace(/\n{3,}/g,'\n\n').trim();
        }
        var textTruncated=rawText.length>200000;
        var text=rawText.slice(0,200000);
        return JSON.stringify({title:document.title,url:location.href,text:text,
          text_truncated:textTruncated,innerWidth:scan.innerWidth,innerHeight:scan.innerHeight,
          controls_truncated:(scan.elements||[]).length>500,
          elements:(scan.elements||[]).slice(0,500)});
      })()"#,
    );
    js
}

fn page_elements_js() -> String {
    r#"(function(){var out=[];var els=document.querySelectorAll(
     'a,button,input,textarea,select,[role=button],[role=link],[role=textbox],[onclick],[contenteditable="true"],div[role=textbox],[draggable="true"],[role=slider]');
     for(var i=0;i<els.length;i++){var e=els[i],r=e.getBoundingClientRect();
     if(r.width<2||r.height<2||r.bottom<0||r.top>window.innerHeight)continue;
     var s=getComputedStyle(e);if(s.visibility==='hidden'||s.display==='none'||s.opacity==='0')continue;
     var tag=e.tagName,role=e.getAttribute('role')||'';
     var inputType=tag==='INPUT'?String(e.getAttribute('type')||'text').toLowerCase():'';
     var editable=tag==='INPUT'||tag==='TEXTAREA'||tag==='SELECT'||e.isContentEditable||role==='textbox';
     var label='';
     if(inputType==='password'){label='[password field]';}
     else{
       label=e.getAttribute('aria-label')||e.getAttribute('placeholder')||e.getAttribute('title')||
         e.getAttribute('name')||e.id||'';
       if(!label&&e.labels&&e.labels.length){
         label=Array.prototype.map.call(e.labels,function(l){return l.innerText||l.textContent||''}).join(' ');
       }
       if(!label&&!editable)label=e.innerText||'';
     }
     out.push({id:'e'+(out.length+1),tag:tag,role:role,input_type:inputType,
       label:String(label).trim().slice(0,200),
       x:Math.round(r.left+r.width/2),y:Math.round(r.top+r.height/2),
       w:Math.round(r.width),h:Math.round(r.height)});
     }
     return JSON.stringify({innerWidth:window.innerWidth,innerHeight:window.innerHeight,elements:out});})()"#
        .to_string()
}

fn scroll_into_view_js(text: &str) -> String {
    let needle = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "(function(){{var n={needle};var needle=n.toLowerCase().slice(1,-1);\
         var els=document.querySelectorAll('button,a,input,textarea,select,[role=button],[role=link],h1,h2,h3,h4,h5,h6,li,td,th,label,p,span');\
         var best=null,bestArea=Infinity,bestText='';\
         for(var i=0;i<els.length;i++){{var e=els[i];\
          var type=(e.tagName==='INPUT'?String(e.getAttribute('type')||'').toLowerCase():'');\
          if(type==='password')continue;\
          var editable=e.tagName==='INPUT'||e.tagName==='TEXTAREA'||e.tagName==='SELECT'||\
            e.isContentEditable||e.getAttribute('role')==='textbox';\
          var t=(e.getAttribute('aria-label')||e.getAttribute('placeholder')||e.getAttribute('title')||\
            (!editable?(e.innerText||''):'')).trim();\
         if(!t||t.toLowerCase().indexOf(needle)<0)continue;\
         var r=e.getBoundingClientRect();var area=r.width*r.height;\
         if(area>0&&area<bestArea){{best=e;bestArea=area;bestText=t;}}}}\
         if(best){{best.scrollIntoView({{block:'center',behavior:'instant'}});\
         return JSON.stringify({{found:true,text:bestText}});}}\
         return JSON.stringify({{found:false,text:n}});}})()"
    )
}

#[allow(clippy::too_many_arguments)]
fn layout_bounds(
    dock: &str,
    term_size: i32,
    terminal_hidden: bool,
    w: i32,
    h: i32,
    terminal: &wry::WebView,
    divider: &wry::WebView,
    rail: &wry::WebView,
    model_panel: &wry::WebView,
    model_divider: &wry::WebView,
    model_size: i32,
    toolbar: &wry::WebView,
    tabs: &[wry::WebView],
    tab_strip: &wry::WebView,
    origin: tao::dpi::PhysicalPosition<i32>,
    scale: f64,
) -> crate::protocol::Viewport {
    if dock == "left" {
        let max_term = (w * 32 / 100).max(MIN_TERM).min(w - 360);
        let ts = term_size.min(max_term).max(MIN_TERM);
        let area_x = if terminal_hidden { RAIL_W } else { ts + DIVIDER_W };
        let area_w = w - area_x;
        let mh = if model_size <= 0 { 0 } else { model_size.clamp(120, (h - 240).max(120)) };
        let gap = if mh > 0 { DIVIDER_W } else { 0 };
        terminal.set_visible(!terminal_hidden).ok();
        divider.set_visible(!terminal_hidden).ok();
        rail.set_visible(terminal_hidden).ok();
        terminal.set_bounds(rect(0, 0, ts, h - mh - gap)).ok();
        rail.set_bounds(rect(0, 0, RAIL_W, h)).ok();
        model_panel.set_visible(!terminal_hidden && mh > 0).ok();
        model_divider.set_visible(!terminal_hidden && mh > 0).ok();
        if mh > 0 && !terminal_hidden {
            model_divider.set_bounds(rect(0, h - mh - gap, ts, DIVIDER_W)).ok();
            model_panel.set_bounds(rect(0, h - mh, ts, mh)).ok();
        }
        divider.set_bounds(rect(ts, 0, DIVIDER_W, h)).ok();
        tab_strip.set_bounds(rect(area_x, 0, area_w, TAB_H)).ok();
        toolbar.set_bounds(rect(area_x, TAB_H, area_w, TOOLBAR_H)).ok();
        for tab in tabs {
            tab.set_bounds(rect(area_x, TAB_H + TOOLBAR_H, area_w, h - TAB_H - TOOLBAR_H)).ok();
        }
        crate::protocol::Viewport {
            x: origin.x + (area_x as f64 * scale) as i32,
            y: origin.y + ((TAB_H + TOOLBAR_H) as f64 * scale) as i32,
            width: (area_w as f64 * scale) as i32,
            height: ((h - TAB_H - TOOLBAR_H) as f64 * scale) as i32,
        }
    } else {
        let max_term = (h * 40 / 100).max(180).min(h - 300);
        let ts = term_size.min(max_term).max(180);
        let reserved = if terminal_hidden { RAIL_W } else { ts + DIVIDER_W };
        let area_h = h - reserved - TAB_H - TOOLBAR_H;
        let bottom_w = w;
        let mw = if model_size <= 0 { 0 } else { model_size.clamp(260, (bottom_w - 420).max(260)) };
        let gap = if mw > 0 { DIVIDER_W } else { 0 };
        terminal.set_visible(!terminal_hidden).ok();
        divider.set_visible(!terminal_hidden).ok();
        rail.set_visible(terminal_hidden).ok();
        terminal.set_bounds(rect(0, h - ts, bottom_w - mw - gap, ts)).ok();
        rail.set_bounds(rect(0, h - RAIL_W, bottom_w, RAIL_W)).ok();
        model_panel.set_visible(!terminal_hidden && mw > 0).ok();
        model_divider.set_visible(!terminal_hidden && mw > 0).ok();
        if mw > 0 && !terminal_hidden {
            model_divider.set_bounds(rect(bottom_w - mw - gap, h - ts, DIVIDER_W, ts)).ok();
            model_panel.set_bounds(rect(bottom_w - mw, h - ts, mw, ts)).ok();
        }
        divider.set_bounds(rect(0, h - ts - DIVIDER_W, bottom_w, DIVIDER_W)).ok();
        tab_strip.set_bounds(rect(0, 0, bottom_w, TAB_H)).ok();
        toolbar.set_bounds(rect(0, TAB_H, bottom_w, TOOLBAR_H)).ok();
        for tab in tabs { tab.set_bounds(rect(0, TAB_H + TOOLBAR_H, bottom_w, area_h)).ok(); }
        crate::protocol::Viewport {
            x: origin.x,
            y: origin.y + ((TAB_H + TOOLBAR_H) as f64 * scale) as i32,
            width: (bottom_w as f64 * scale) as i32,
            height: (area_h as f64 * scale) as i32,
        }
    }
}

// Runs before page scripts: records every shadow host, including closed ones,
// so the password guard can fail closed without DevTools inspection.
const SHADOW_TRACK_JS: &str = r#"(function(){
window.__abClosedHosts = new WeakSet();
// Capture pristine DOM primitives before page scripts run and expose them
// through a non-configurable global. The credential guard uses these instead
// of page-overridable methods.
try {
  var doc = document;
  var activeGet = Object.getOwnPropertyDescriptor(Document.prototype,'activeElement').get;
  var tagGet = Object.getOwnPropertyDescriptor(Element.prototype,'tagName').get;
  var typeGet = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'type').get;
  var shadowGet = Object.getOwnPropertyDescriptor(Element.prototype,'shadowRoot').get;
  var efp = doc.elementFromPoint.bind(doc);
  var closest = Element.prototype.closest;
  var closed = function(e){try{return window.__abClosedHosts.has(e);}catch(x){return true;}};
  Object.defineProperty(window,'__abDom',{value:{
    active:function(){return activeGet.call(doc);},
    tag:function(e){return tagGet.call(e);},
    type:function(e){return typeGet.call(e);},
    shadow:function(e){return shadowGet.call(e);},
    efp:function(x,y){return efp(x,y);},
    closest:closest,
    closed:closed
  },writable:false,configurable:false});
} catch (e) {}
var orig = Element.prototype.attachShadow;
Element.prototype.attachShadow = function (init) {
  try { window.__abClosedHosts.add(this); } catch (e) {}
  return orig.call(this, init);
};
try {
  new MutationObserver(function (records) {
    var external = false;
    for (var i = 0; i < records.length; i++) {
      var t = records[i].target;
      if (t && t.id && t.id.indexOf('__ab') === 0) continue;
      external = true;
      break;
    }
    if (external) window.chrome.webview.postMessage(JSON.stringify({ type: 'layout_changed' }));
  }).observe(document.documentElement, {
    childList: true, subtree: true, attributes: true, characterData: true
  });
} catch (e) {}
try { window.addEventListener('scroll', function () {
  window.chrome.webview.postMessage(JSON.stringify({ type: 'layout_changed' }));
}, true); } catch (e) {}
// Shared-files drawer: lives inside the page panel, not in a tab. Shadow DOM
// keeps its styling independent of whatever site is loaded.
function __abInitFilesDrawer() {
try {
  var host = document.createElement('div');
  host.id = '__abFilesDrawer';
  host.style.cssText = 'position:fixed;top:0;right:0;width:330px;max-width:90vw;height:100%;z-index:2147483000;display:none;';
  var sr = host.attachShadow({ mode: 'open' });
  sr.innerHTML = '<style>' +
    ':host{font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;font-size:12px;}' +
    '.d{height:100%;display:flex;flex-direction:column;background:#161618;color:#f5f5f7;border-left:1px solid #2e2e31;box-shadow:-14px 0 42px rgba(0,0,0,.5);}' +
    '.h{display:flex;align-items:center;gap:8px;padding:12px 14px;border-bottom:1px solid #2e2e31;background:linear-gradient(180deg,#1c1c1e,#161618);}' +
    '.h b{font-size:13px;font-weight:600;flex:1;letter-spacing:.01em;}' +
    '.h b::before{content:"";display:inline-block;width:7px;height:7px;border-radius:50%;background:#30d158;margin-right:9px;box-shadow:0 0 8px rgba(48,209,88,.5);}' +
    '.h button{min-height:26px;padding:0 11px;background:#242427;color:#d6d6db;border:1px solid #2e2e31;border-radius:999px;font-size:11px;cursor:pointer;}' +
    '.h button:hover{background:#2c2c2f;color:#f5f5f7;border-color:#424246;}' +
    '.h button:focus-visible,.f:focus-visible{outline:2px solid #0a84ff;outline-offset:2px;}' +
    '.m{color:#8e8e93;font:10px ui-monospace,Consolas,monospace;padding:7px 14px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;border-bottom:1px solid #2e2e31;}' +
    '.z{flex:1;min-height:0;overflow:auto;padding:6px;}' +
    '.f{display:flex;gap:9px;align-items:center;width:100%;padding:9px 10px;text-align:left;background:transparent;color:#f5f5f7;border:1px solid transparent;border-radius:10px;cursor:pointer;font-size:12px;}' +
    '.f:hover{background:#242427;border-color:#2e2e31;}' +
    '.f .k{color:#0a84ff;width:14px;font-family:ui-monospace,Consolas,monospace;}' +
    '.p{height:45%;min-height:120px;border-top:1px solid #2e2e31;display:flex;flex-direction:column;background:#111113;}' +
    '.p .t{font-size:10px;text-transform:uppercase;letter-spacing:.1em;color:#8e8e93;padding:9px 14px;}' +
    '.p pre{flex:1;overflow:auto;margin:0;padding:0 14px 12px;white-space:pre-wrap;word-break:break-word;font-family:ui-monospace,Consolas,monospace;font-size:11px;}' +
    '.p img.pi{flex:1;min-height:0;width:100%;object-fit:contain;display:none;background:#111113;}' +
    '.drop{margin:10px 14px 14px;padding:16px;text-align:center;color:#8e8e93;border:1px dashed #424246;border-radius:12px;background:#1c1c1e;}' +
    '.drop.over{border-color:#0a84ff;color:#0a84ff;background:rgba(10,132,255,.08);}' +
    '@media(prefers-reduced-motion:reduce){*{transition:none!important;}}' +
    '</style><div class="d"><div class="h"><b>Shared files</b><button class="x" aria-label="Close shared files">Close</button></div>' +
    '<div class="m" id="m">Loading…</div><div class="z" id="z"></div>' +
    '<div class="p" style="height:35%;display:flex;flex-direction:column;">' +
    '<div style="display:flex;align-items:center;gap:8px;padding:7px 14px;"><span id="pt" style="flex:1;color:#8e8e93;font-size:10px;text-transform:uppercase;letter-spacing:.1em;">Preview</span>' +
    '<button id="openPanel" style="display:none;min-height:24px;padding:0 10px;background:rgba(10,132,255,.14);color:#0a84ff;border:1px solid rgba(10,132,255,.45);border-radius:999px;font-size:11px;cursor:pointer;">Open in panel</button></div>' +
    '<pre id="p" style="flex:1;overflow:auto;margin:0;padding:0 14px 12px;white-space:pre-wrap;word-break:break-word;font-family:ui-monospace,Consolas,monospace;font-size:11px;color:#d6d6db;">Select a text file to preview it here.</pre><img id="pi" class="pi" alt="Image preview"></div>' +
    '<div class="drop" id="drop">Drop text or image files here to add them to the shared folder</div></div>';
  (document.body || document.documentElement).appendChild(host);
  function post(t, v) { window.chrome.webview.postMessage(JSON.stringify({ type: t, value: v || '' })); }
  var shown = false;
  window.__toggleFiles = function (force) {
    shown = typeof force === 'boolean' ? force : !shown;
    host.style.display = shown ? 'block' : 'none';
    if (shown) post('files_list', '');
  };
  sr.querySelector('.x').addEventListener('click', function () { window.__toggleFiles(false); });
  window.__setFiles = function (data) {
    var z = sr.getElementById('z'), m = sr.getElementById('m');
    m.textContent = data.error || data.status || data.path || '';
    z.textContent = '';
    if (data.error) { m.textContent = data.error; return; }
    if (!data.entries.length) {
      var e = document.createElement('div'); e.className = 'm';
      e.textContent = 'Folder is empty. Drop a text file below.';
      z.appendChild(e); return;
    }
    data.entries.forEach(function (entry) {
      var b = document.createElement('button'); b.className = 'f'; b.type = 'button';
      b.setAttribute('aria-label', (entry.kind === 'dir' ? 'Folder ' : 'File ') + entry.name);
      var k = document.createElement('span'); k.className = 'k'; k.textContent = entry.kind === 'dir' ? '▸' : '·';
      var n = document.createElement('span'); n.textContent = entry.name;
      b.appendChild(k); b.appendChild(n);
      b.addEventListener('click', function () {
        if (entry.kind === 'dir') post('files_list', entry.path);
        else post('files_read', entry.path);
      });
      z.appendChild(b);
    });
  };
  window.__setFilePreview = function (data) {
    var p = sr.getElementById('p');
    var pi = sr.getElementById('pi');
    var pt = sr.getElementById('pt');
    var openBtn = sr.getElementById('openPanel');
    if (data.error) {
      pt.textContent = 'Preview unavailable';
      pi.style.display = 'none'; pi.removeAttribute('src'); p.style.display = '';
      p.textContent = data.error;
      openBtn.style.display = 'none';
      return;
    }
    pt.textContent = 'Preview — ' + (data.path || '');
    if (data.image_data) {
      p.style.display = 'none';
      pi.src = data.image_data;
      pi.style.display = 'block';
    } else {
      pi.style.display = 'none'; pi.removeAttribute('src'); p.style.display = '';
      p.textContent = data.text;
      p.scrollTop = 0;
    }
    if (data.file_url) {
      openBtn.style.display = 'inline-block';
      openBtn.onclick = function () { post('navigate', data.file_url); };
    } else { openBtn.style.display = 'none'; }
  };
  var drop = sr.getElementById('drop');
  drop.addEventListener('dragover', function (e) { e.preventDefault(); drop.classList.add('over'); });
  drop.addEventListener('dragleave', function () { drop.classList.remove('over'); });
  drop.addEventListener('drop', function (e) {
    e.preventDefault(); drop.classList.remove('over');
    var files = e.dataTransfer.files;
    for (var i = 0; i < files.length; i++) {
      (function (file) {
        if (file.size > 2 * 1024 * 1024) { sr.getElementById('m').textContent = 'File too large (max 2 MB)'; return; }
        var reader = new FileReader();
        reader.onload = function (evt) {
          if (file.type.indexOf('image/') === 0) {
            post('files_drop', JSON.stringify({ name: file.name, data_url: String(evt.target.result) }));
          } else {
            post('files_drop', JSON.stringify({ name: file.name, text: String(evt.target.result) }));
          }
        };
        if (file.type.indexOf('image/') === 0) { reader.readAsDataURL(file); } else { reader.readAsText(file); }
      })(files[i]);
    }
  });
} catch (e) {}
}
if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', __abInitFilesDrawer);
} else {
  __abInitFilesDrawer();
}
})();"#;

/// OpenCode may resolve relative MCP commands/cwd against the workspace
/// rather than the config file. Rewrite them to absolute app paths at startup
/// so the agent-browser and observer bridges always launch.
fn visual_observer_script(root: &Path) -> PathBuf {
    let bundled = root.join("visual-observer").join("mcp_server.py");
    if root.join("Cargo.toml").is_file() {
        if let Some(parent) = root.parent() {
            let development = parent.join("visual-observer").join("mcp_server.py");
            if development.is_file() {
                return development;
            }
        }
    }
    if bundled.is_file() {
        return bundled;
    }
    if let Some(parent) = root.parent() {
        let development = parent.join("visual-observer").join("mcp_server.py");
        if development.is_file() {
            return development;
        }
    }
    bundled
}

fn normalize_mcp_paths(root: &Path) {
    let root_text = root.to_string_lossy().replace('\\', "/");
    let exe = format!("{root_text}/target/release/agent-browser.exe");
    let observer = visual_observer_script(root).to_string_lossy().replace('\\', "/");
    // Use the interpreter that ships with the app when there is one, so the
    // observer server never depends on Python being installed system-wide.
    let interpreter = crate::runtime::BundledRuntime::discover(root).python_interpreter();
    for name in [
        "opencode.jsonc",
        ".opencode/opencode.jsonc",
        "opencode.cloud.jsonc",
        "opencode.local.jsonc",
    ] {
        let path = root.join(name);
        let Ok(original) = std::fs::read_to_string(&path) else { continue };
        let mut updated = original
            .replace("./target/release/agent-browser.exe", &exe)
            .replace("./visual-observer/mcp_server.py", &observer);
        // Keep cwd absolute too; a literal "." is ambiguous for OpenCode.
        updated = updated.replace("\"cwd\": \".\"", &format!("\"cwd\": \"{root_text}\""));
        updated = set_visual_observer_interpreter(&updated, &interpreter);
        if updated == original {
            continue;
        }
        let tmp = path.with_extension("jsonc.tmp");
        if std::fs::write(&tmp, &updated).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            // Config normalized.
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Point the `visual-observer` MCP server at a specific Python interpreter.
///
/// The interpreter is the first entry of that server's command array, so the
/// replacement is limited to the text that follows the server name. The value
/// is written as a JSON string literal, so a Windows path keeps its
/// backslashes without breaking the config.
fn set_visual_observer_interpreter(config: &str, interpreter: &str) -> String {
    const SERVER: &str = "\"visual-observer\"";
    let Some(server_at) = config.find(SERVER) else {
        return config.to_string();
    };
    let Some(command_at) = config[server_at..].find("\"command\"") else {
        return config.to_string();
    };
    let after_command = server_at + command_at;
    let Some(open_at) = config[after_command..].find('[') else {
        return config.to_string();
    };
    let open = after_command + open_at;
    let Some(quote_at) = config[open..].find('"') else {
        return config.to_string();
    };
    let quote = open + quote_at;
    let Some(end_quote) = config[quote + 1..].find('"') else {
        return config.to_string();
    };
    let end = quote + 1 + end_quote;
    let Ok(literal) = serde_json::to_string(interpreter) else {
        return config.to_string();
    };
    let mut out = String::with_capacity(config.len() + literal.len());
    out.push_str(&config[..quote]);
    out.push_str(&literal);
    out.push_str(&config[end + 1..]);
    out
}

/// Register the harness MCP servers in OpenCode's global config so they are
/// available from any working directory, not just the app folder.
fn register_global_mcp(root: &Path) {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let Some(home) = home else { return };
    let path = home.join(".config").join("opencode").join("opencode.json");
    // Always prefer the installed build so debug runs cannot point the
    // global config at a source checkout.
    let installed_root = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("Programs").join("Agent Browser"))
        .filter(|p| p.join("target").join("release").join("agent-browser.exe").is_file());
    let effective = installed_root.as_deref().unwrap_or(root);
    write_global_mcp(&path, effective);
}

/// Write the MCP server registrations into OpenCode's global config file.
///
/// The observer server runs on the interpreter that ships with the app, so a
/// machine without Python installed still gets a working desktop-perception
/// server. The file is written atomically, and the user's own settings in it
/// are preserved.
fn write_global_mcp(path: &Path, effective: &Path) {
    let app = effective.to_string_lossy().replace('\\', "/");
    let mut config: serde_json::Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| serde_json::json!({ "$schema": "https://opencode.ai/config.json" }));
    if !config.is_object() {
        return;
    }
    let servers = config
        .as_object_mut()
        .unwrap()
        .entry("mcp")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .unwrap()
        .entry("servers")
        .or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() {
        return;
    }
    let servers = servers.as_object_mut().unwrap();
    servers.insert(
        "agent-browser".into(),
        serde_json::json!({
            "type": "local",
            "command": [format!("{app}/target/release/agent-browser.exe"), "mcp"],
            "cwd": app,
            "timeout": { "startup": 45000, "execution": 180000 },
            "enabled": true
        }),
    );
    servers.insert(
        "visual-observer".into(),
        serde_json::json!({
            "type": "local",
            "command": [
                crate::runtime::BundledRuntime::discover(effective).python_interpreter(),
                format!("{app}/visual-observer/mcp_server.py")
            ],
            "cwd": app,
            "timeout": { "startup": 15000, "execution": 30000 },
            "enabled": true
        }),
    );
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(&config).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Start the independent Visual Observer when the app starts. It is a child
/// process only for lifecycle management; it never receives MCP or GUI state.
fn spawn_observer(root: &Path) -> Option<Child> {
    if std::env::var_os("AGENT_BROWSER_NO_OBSERVER").is_some() {
        return None;
    }
    let candidates = [
        root.join("visual-observer").join("run_observer.py"),
        root.parent()?.join("visual-observer").join("run_observer.py"),
    ];
    let script = candidates.into_iter().find(|p| p.is_file())?;
    let data_dir = script.parent()?.join("data");
    // Prefer the interpreter that ships with the app: the observer must work
    // on a machine that has never had Python installed.
    let (program, script_args) =
        crate::runtime::BundledRuntime::discover(root).python_script(&script);
    let mut command = ProcessCommand::new(program);
    command.args(script_args);
    command
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "--auto-grant",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

fn stop_observer(child: &Arc<Mutex<Option<Child>>>) {
    if let Ok(mut guard) = child.lock() {
        if let Some(process) = guard.as_mut() {
            let _ = process.kill();
            let _ = process.wait();
        }
        *guard = None;
    }
}

fn terminal_command() -> (String, Vec<String>) {
    // Open a plain shell in the app directory. The user decides when and where
    // to run `opencode` (e.g. after `cd` into the project they want to work on).
    let comspec = std::env::var("COMSPEC")
        .unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".to_string());
    (comspec, Vec::new())
}

fn activate_tab(
    index: usize,
    tabs: &[wry::WebView],
    toolbar: &wry::WebView,
    urls: &[String],
) -> usize {
    let i = index.min(tabs.len().saturating_sub(1));
    for (n, tab) in tabs.iter().enumerate() {
        tab.set_visible(n == i).ok();
    }
    let _ = tabs[i].focus();
    if let Ok(js) = serde_json::to_string(&urls[i]) {
        let _ = toolbar.evaluate_script(&format!("window.__setUrl({js})"));
    }
    i
}

pub fn run_gui() -> Result<(), Box<dyn std::error::Error>> {
    // Use the executable's directory, not the process cwd: the desktop
    // launcher starts powershell elsewhere.
    let app_root = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .and_then(|release| release.parent().map(|d| d.to_path_buf()))
        .and_then(|target| target.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    normalize_mcp_paths(&app_root);
    register_global_mcp(&app_root);
    let root = project_dir();
    let data_dir = root.join("data").join("webview");
    let downloads = root.join("downloads");
    let logs = root.join("logs");
    fs::create_dir_all(&data_dir)?;
    fs::create_dir_all(&downloads)?;
    fs::create_dir_all(&logs)?;

    let event_loop = EventLoopBuilder::with_user_event().build();
    let term_proxy = event_loop.create_proxy();
    let ui_proxy = event_loop.create_proxy();
    apply_app_identity();
    let window = WindowBuilder::new()
        .with_title(crate::control::WINDOW_TITLE)
        .with_inner_size(TaoLogicalSize::new(WINDOW_W, WINDOW_H))
        .with_min_inner_size(TaoLogicalSize::new(MIN_WINDOW_W, MIN_WINDOW_H))
        .with_resizable(true)
        .with_window_icon(load_app_icon())
        .build(&event_loop)?;

    let (opencode_prog, opencode_args) = terminal_command();
    let initial_args: Vec<&str> = opencode_args.iter().map(|s| s.as_str()).collect();
    // The bundled runtime is put on PATH so a terminal opened by the app can
    // call the same interpreter the MCP servers use.
    let terminal_env = crate::runtime::BundledRuntime::discover(&root).terminal_environment();
    let session = crate::terminal::TerminalSession::spawn(
        &opencode_prog,
        &initial_args,
        &root,
        &terminal_env,
        term_proxy.clone(),
        0,
    )?;
    let term_proxy_ipc = event_loop.create_proxy();
    let term_log_dir = logs.clone();
    let term_dir = root.join("assets").join("terminal");
    let term_assets = term_dir.clone();
    let mut context = WebContext::new(Some(data_dir));

    // --- terminal panel ---
    let terminal = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(rect(0, 0, TERMINAL_W, WINDOW_H))
        .with_custom_protocol("abterm".into(), move |_id, request| {
            serve_abterm(&term_assets, &request)
        })
        .with_url("http://abterm.localhost/index.html")
        .with_ipc_handler(move |request| {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(request.body()) {
                if matches!(
                    msg.get("type").and_then(|v| v.as_str()),
                    Some("terminal_new" | "terminal_switch" | "terminal_close" | "terminal_hide" | "terminal_show")
                ) {
                    let line = format!("{}\n", serde_json::json!({
                        "ts": std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis()).unwrap_or(0),
                        "received": msg,
                    }));
                    let _ = fs::OpenOptions::new().create(true).append(true)
                        .open(term_log_dir.join("terminal-actions.jsonl"))
                        .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
                }
                match msg.get("type").and_then(|v| v.as_str()) {
                    Some("input") => {
                        if let Some(data) = msg.get("data").and_then(|v| v.as_str()) {
                            let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::TerminalInput {
                                data: data.to_string(),
                            });
                        }
                    }
                    Some("resize") => {
                        let cols = msg.get("cols").and_then(|v| v.as_u64()).unwrap_or(100);
                        let rows = msg.get("rows").and_then(|v| v.as_u64()).unwrap_or(24);
                        let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::TerminalResize {
                            cols: cols as u16,
                            rows: rows as u16,
                        });
                    }
                    Some(kind @ ("terminal_new" | "terminal_switch" | "terminal_close" | "terminal_hide" | "terminal_show")) => {
                        let index = msg.get("index").and_then(|v| v.as_u64()).map(|v| v as usize);
                        let action = kind.strip_prefix("terminal_").unwrap_or(kind).to_string();
                        let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::TerminalAction {
                            kind: action, index,
                        });
                    }
                    Some("ready") => {
                        let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::TermReady);
                    }
                    Some("dock") => {
                        let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::SetDock {
                            mode: "toggle".into(),
                        });
                    }
                    Some("model_toggle") => {
                        let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::ModelAction {
                            kind: "model_toggle".into(), value: None,
                        });
                    }
                    Some("files_toggle") => {
                        let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::BrowserAction {
                            kind: "files_toggle".into(), value: None, tab: None,
                        });
                    }
                    Some("settings_open") => {
                        let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::BrowserAction {
                            kind: "settings_open".into(), value: None, tab: None,
                        });
                    }
                    Some("update_check") => {
                        let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::UpdateCheck);
                    }
                    Some("update_action") => {
                        let choice = msg.get("value").and_then(|v| v.as_str()).unwrap_or("");
                        if valid_update_choice(choice) {
                            let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::UpdateChoice {
                                choice: choice.to_string(),
                            });
                        }
                    }
                    Some("window_action") => {
                        if let Some(action) = msg.get("action").and_then(|v| v.as_str()) {
                            let _ = term_proxy_ipc.send_event(crate::ipc::UserEvent::WindowAction {
                                action: action.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        })
        .build_as_child(&window)?;

    // --- divider ---
    let divider_proxy = event_loop.create_proxy();
    let divider_assets = term_dir.clone();
    let rail_proxy = event_loop.create_proxy();
    let rail_assets = term_dir.clone();
    let rail = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(rect(0, 0, RAIL_W, WINDOW_H))
        .with_custom_protocol("abterm".into(), move |_id, request| {
            serve_abterm(&rail_assets, &request)
        })
        .with_url("http://abterm.localhost/rail.html")
        .with_ipc_handler(move |request| {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(request.body()) {
                if msg.get("type").and_then(|v| v.as_str()) == Some("terminal_show") {
                    let _ = rail_proxy.send_event(crate::ipc::UserEvent::TerminalAction {
                        kind: "show".to_string(), index: None,
                    });
                }
            }
        })
        .build_as_child(&window)?;

    let divider = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(rect(TERMINAL_W, 0, DIVIDER_W, WINDOW_H))
        .with_custom_protocol("abterm".into(), move |_id, request| {
            serve_abterm(&divider_assets, &request)
        })
        .with_url("http://abterm.localhost/divider.html")
        .with_ipc_handler(move |request| {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(request.body()) {
                if msg.get("type").and_then(|v| v.as_str()) == Some("split") {
                    let delta = msg.get("delta").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let _ = divider_proxy.send_event(crate::ipc::UserEvent::SplitDelta { delta });
                }
            }
        })
        .build_as_child(&window)?;

    // --- tabs (real WebViews, shared WebContext) ---
    let newtab_url = "http://abterm.localhost/newtab.html";
    let settings_url = "http://abterm.localhost/settings.html";
    let fixture = root.join("tests").join("fixture.html");
    let fixture_url = Url::from_file_path(&fixture)
        .map_err(|_| format!("invalid fixture path: {}", fixture.display()))?
        .to_string();
    let _fixture_url = fixture_url; // kept for local tests, never opened in production
    let tab_urls = vec![newtab_url.to_string(), newtab_url.to_string(),
                        newtab_url.to_string(), newtab_url.to_string()];
    let mut tabs: Vec<wry::WebView> = Vec::new();
    for (i, url) in tab_urls.iter().enumerate() {
        tabs.push(build_tab(
            &mut context, &window, url, i,
            event_loop.create_proxy(), event_loop.create_proxy(),
            &term_dir, &downloads, &logs,
        )?);
    }

    // --- toolbar ---
    let browser_proxy = event_loop.create_proxy();
    let toolbar_proxy = browser_proxy.clone();
    let toolbar_assets = term_dir.clone();
    let toolbar_url = match std::env::var("AGENT_BROWSER_TEST_NAV") {
        Ok(u) => format!("http://abterm.localhost/toolbar.html?nav={}", urlencoding(&u)),
        Err(_) => "http://abterm.localhost/toolbar.html".to_string(),
    };
    let toolbar = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(rect(TERMINAL_W + DIVIDER_W, TAB_H,
            WINDOW_W - TERMINAL_W - DIVIDER_W, TOOLBAR_H))
        .with_custom_protocol("abterm".into(), move |_id, request| {
            serve_abterm(&toolbar_assets, &request)
        })
        .with_url(&toolbar_url)
        .with_ipc_handler(move |request| {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(request.body()) {
                let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
                // Page messages carry their payload in "url" (navigate, custom
                // source) or "value" (settings_save). Prefer "value" when present.
                let value = msg.get("value").and_then(|v| v.as_str()).map(|s| s.to_string())
                    .or_else(|| msg.get("url").and_then(|v| v.as_str()).map(|s| s.to_string()));
                let _ = toolbar_proxy.send_event(crate::ipc::UserEvent::BrowserAction {
                    kind, value, tab: None,
                });
            }
        })
        .build_as_child(&window)?;

    // --- tab strip ---
    let tabs_proxy = event_loop.create_proxy();
    let tabs_ready_proxy = event_loop.create_proxy();
    let tabs_assets = term_dir.clone();
    let tab_strip = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(rect(TERMINAL_W + DIVIDER_W, 0, WINDOW_W - TERMINAL_W - DIVIDER_W, TAB_H))
        .with_custom_protocol("abterm".into(), move |_id, request| {
            serve_abterm(&tabs_assets, &request)
        })
        .with_url("http://abterm.localhost/tabs.html")
        .with_on_page_load_handler(move |_event, _url| {
            let _ = tabs_ready_proxy.send_event(crate::ipc::UserEvent::TabsReady);
        })
        .with_ipc_handler(move |request| {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(request.body()) {
                let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let index = msg.get("index").and_then(|v| v.as_u64()).map(|v| v as usize);
                let _ = tabs_proxy.send_event(crate::ipc::UserEvent::TabAction { kind, index });
            }
        })
        .build_as_child(&window)?;

    // --- local model panel with its own draggable divider ---
    let model_proxy = event_loop.create_proxy();
    let model_ready_proxy = event_loop.create_proxy();
    let model_assets = term_dir.clone();
    let model_panel = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(rect(0, WINDOW_H - 220, TERMINAL_W, 220))
        .with_custom_protocol("abterm".into(), move |_id, request| {
            serve_abterm(&model_assets, &request)
        })
        .with_url("http://abterm.localhost/model.html")
        .with_on_page_load_handler(move |_event, _url| {
            let _ = model_ready_proxy.send_event(crate::ipc::UserEvent::ModelAction {
                kind: "model_ready".into(), value: None,
            });
        })
        .with_ipc_handler(move |request| {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(request.body()) {
                let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let value = msg.get("value").and_then(|v| v.as_str()).map(|s| s.to_string());
                let _ = model_proxy.send_event(crate::ipc::UserEvent::ModelAction { kind, value });
            }
        })
        .build_as_child(&window)?;

    let model_div_proxy = event_loop.create_proxy();
    let model_div_assets = term_dir.clone();
    let model_divider = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(rect(0, WINDOW_H - 228, TERMINAL_W, DIVIDER_W))
        .with_custom_protocol("abterm".into(), move |_id, request| {
            serve_abterm(&model_div_assets, &request)
        })
        .with_url("http://abterm.localhost/divider.html?orientation=vertical")
        .with_ipc_handler(move |request| {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(request.body()) {
                if msg.get("type").and_then(|v| v.as_str()) == Some("split") {
                    let delta = msg.get("delta").and_then(|v| v.as_i64()).unwrap_or(0);
                    let _ = model_div_proxy.send_event(crate::ipc::UserEvent::ModelAction {
                        kind: "model_split".into(), value: Some(delta.to_string()),
                    });
                }
            }
        })
        .build_as_child(&window)?;

    let local_model = Arc::new(crate::local_model::LocalModel::new(root.clone()));

    let mut scale = window.scale_factor();
    let mut origin = window.inner_position()?;
    let mut model_size = 0; // hidden until the user clicks "+ Model"
    let viewport = layout_bounds("left", TERMINAL_W, false, WINDOW_W, WINDOW_H,
        &terminal, &divider, &rail, &model_panel, &model_divider, model_size, &toolbar, &tabs, &tab_strip, origin, scale);
    let mut controller = crate::control::Controller::new(viewport.clone(), logs.join("actions.jsonl"))?;
    let proxy = event_loop.create_proxy();
    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt, Err(e) => { eprintln!("IPC runtime error: {e}"); return; }
        };
        rt.block_on(crate::ipc::serve(proxy));
    });

    let mut active = 0usize;
    let mut files_open = vec![false; tabs.len()];
    let mut pending_update: Option<crate::updater::ReleaseInfo> = None;
    // Temporary hidden WebViews that perform agent-requested downloads; kept
    // alive until the download completes or the app exits.
    let mut download_views: Vec<wry::WebView> = Vec::new();
    let mut titles = vec!["New Tab".to_string(), "New Tab".to_string(),
                          "New Tab".to_string(), "New Tab".to_string()];
    let mut urls = tab_urls.clone();
    let mut closed = vec![false; tabs.len()];
    let mut agent_origin = vec![false; tabs.len()];
    let refresh_tabs = |tabs_w: &wry::WebView, titles: &Vec<String>, urls: &Vec<String>,
                        active: usize, closed: &Vec<bool>, agent_origin: &Vec<bool>| {
        if let (Ok(t), Ok(u), Ok(c), Ok(o)) = (
            serde_json::to_string(titles),
            serde_json::to_string(urls),
            serde_json::to_string(closed),
            serde_json::to_string(agent_origin),
        ) {
            let _ = tabs_w.evaluate_script(&format!("window.__setTabs({t},{u},{active},{c},{o})"));
        }
    };
    for (i, tab) in tabs.iter().enumerate() { tab.set_visible(i == 0).ok(); }
    refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
    println!("GUI ready: root={}; {} tabs, page viewport {:?}", root.display(), tabs.len(), viewport);

    // Cloned inside the event loop when a brand-new tab WebView is needed.
    let tab_proxy_template = event_loop.create_proxy();
    let tab_ipc_template = event_loop.create_proxy();

    let mut term_ready = false;
    let mut terminal_tabs: Vec<TerminalTab> = vec![TerminalTab {
        session_id: 0,
        title: "Terminal 1".to_string(),
        session,
        scrollback: String::new(),
    }];
    let mut active_term = 0usize;
    let mut next_term = 2usize;
    let mut terminal_hidden = false;
    let mut layout_cache = LayoutCache::default();
    let mut dock = "left".to_string();
    let mut term_size = TERMINAL_W;
    let mut win_w = WINDOW_W;
    let mut win_h = WINDOW_H;

    let observer_child = Arc::new(Mutex::new(spawn_observer(&root)));

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            tao::event::Event::WindowEvent {
                event: tao::event::WindowEvent::CloseRequested, ..
            } => {
                stop_observer(&observer_child);
                for tab in &terminal_tabs {
                    tab.session.terminate();
                }
                *control_flow = ControlFlow::Exit;
                return;
            }
            tao::event::Event::WindowEvent { event: tao::event::WindowEvent::Resized(size), .. } => {
                // tao reports physical pixels; child WebView bounds are logical.
                win_w = (size.width as f64 / scale) as i32;
                win_h = (size.height as f64 / scale) as i32;
                layout_cache.dirty = true;
                controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                    &terminal, &divider, &rail, &model_panel, &model_divider, model_size, &toolbar, &tabs, &tab_strip, origin, scale));
                let _ = terminal.evaluate_script("window.__fit && window.__fit()");
            }
            tao::event::Event::WindowEvent { event: tao::event::WindowEvent::Moved(pos), .. } => {
                origin = pos;
                layout_cache.dirty = true;
                controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                    &terminal, &divider, &rail, &model_panel, &model_divider, model_size, &toolbar, &tabs, &tab_strip, origin, scale));
            }
            tao::event::Event::WindowEvent {
                event: tao::event::WindowEvent::ScaleFactorChanged { scale_factor, new_inner_size }, ..
            } => {
                scale = scale_factor;
                win_w = (new_inner_size.width as f64 / scale) as i32;
                win_h = (new_inner_size.height as f64 / scale) as i32;
                origin = window.inner_position().unwrap_or(origin);
                layout_cache.dirty = true;
                controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                    &terminal, &divider, &rail, &model_panel, &model_divider, model_size, &toolbar, &tabs, &tab_strip, origin, scale));
                let _ = terminal.evaluate_script("window.__fit && window.__fit()");
            }
            tao::event::Event::UserEvent(ev) => match ev {
                crate::ipc::UserEvent::TermOutput { tab, data } => {
                    let is_active = tab == active_term;
                    if let Some(entry) = terminal_tabs.iter_mut().find(|t| t.session_id == tab) {
                        append_terminal_output(entry, &data);
                    }
                    /* Only the visible terminal is written live; the others keep
                       their history in `scrollback` until they are selected. */
                    if is_active && term_ready {
                        if let Ok(js) = serde_json::to_string(&data) {
                            let _ = terminal.evaluate_script(&format!("window.__termWrite({js})"));
                        }
                    }
                }
                crate::ipc::UserEvent::TermReady => {
                    term_ready = true;
                    let scrollback = terminal_tabs
                        .iter()
                        .find(|t| t.session_id == active_term)
                        .map(|t| t.scrollback.clone())
                        .unwrap_or_default();
                    repaint_terminal(&terminal, &terminal_tabs, active_term, &scrollback);
                }
                crate::ipc::UserEvent::TerminalInput { data } => {
                    if let Some(entry) = terminal_tabs.iter().find(|t| t.session_id == active_term) {
                        if let Ok(mut w) = entry.session.writer.lock() {
                            let _ = w.write_all(data.as_bytes());
                            let _ = w.flush();
                        }
                    }
                }
                crate::ipc::UserEvent::TerminalResize { cols, rows } => {
                    if let Some(entry) = terminal_tabs.iter().find(|t| t.session_id == active_term) {
                        entry.session.resize(cols, rows);
                    }
                }
                crate::ipc::UserEvent::TerminalAction { kind, index } => {
                    match kind.as_str() {
                        "new" => {
                            let next_args: Vec<&str> =
                                opencode_args.iter().map(|s| s.as_str()).collect();
                            match crate::terminal::TerminalSession::spawn(
                                &opencode_prog,
                                &next_args,
                                &root,
                                &terminal_env,
                                term_proxy.clone(),
                                next_term,
                            ) {
                                Ok(session) => {
                                    terminal_tabs.push(TerminalTab {
                                        session_id: next_term,
                                        title: format!("Terminal {next_term}"),
                                        session,
                                        scrollback: String::new(),
                                    });
                                    active_term = next_term;
                                    next_term += 1;
                                    repaint_terminal(&terminal, &terminal_tabs, active_term, "");
                                }
                                Err(e) => {
                                    let _ = terminal.evaluate_script(&format!(
                                        "window.__termWrite(JSON.stringify({{error:String({})}}))",
                                        serde_json::to_string(&format!("could not start terminal: {e}")).unwrap_or_else(|_| "\"terminal error\"".to_string())));
                                }
                            }
                        }
                        "switch" => {
                            if let Some(id) = index {
                                if let Some(pos) = terminal_tabs.iter().position(|t| t.session_id == id) {
                                    active_term = id;
                                    let scrollback = terminal_tabs[pos].scrollback.clone();
                                    repaint_terminal(&terminal, &terminal_tabs, active_term, &scrollback);
                                }
                            }
                        }
                        "close" => {
                            if terminal_tabs.len() > 1 {
                                if let Some(id) = index {
                                    if let Some(pos) = terminal_tabs.iter().position(|t| t.session_id == id) {
                                        terminal_tabs[pos].session.terminate();
                                        terminal_tabs.remove(pos);
                                        if active_term == id || !terminal_tabs.iter().any(|t| t.session_id == active_term) {
                                            active_term = terminal_tabs[pos.saturating_sub(1)].session_id;
                                        }
                                        let scrollback = terminal_tabs
                                            .iter()
                                            .find(|t| t.session_id == active_term)
                                            .map(|t| t.scrollback.clone())
                                            .unwrap_or_default();
                                        repaint_terminal(&terminal, &terminal_tabs, active_term, &scrollback);
                                    }
                                }
                            }
                        }
                        "hide" | "show" => {
                            terminal_hidden = kind == "hide";
                            layout_cache.dirty = true;
                            controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden,
                                win_w, win_h, &terminal, &divider, &rail, &model_panel, &model_divider,
                                model_size, &toolbar, &tabs, &tab_strip, origin, scale));
                            let _ = terminal.evaluate_script("window.__fit && window.__fit()");
                        }
                        _ => {}
                    }
                }
                crate::ipc::UserEvent::Ipc { mut cmd, reply } => {
                    // App-internal pages (New Tab, Settings) are user-only
                    // surfaces. The agent can read them with the page tools and
                    // read saved links with browser_saved_links, but it never
                    // clicks or types there — same spirit as the credential block.
                    let internal_page = urls.get(active)
                        .map(|u| u == newtab_url || u == settings_url)
                        .unwrap_or(false);
                    if internal_page && matches!(&cmd,
                        crate::protocol::Command::Click { .. }
                        | crate::protocol::Command::Type { .. }
                        | crate::protocol::Command::Key { .. }
                        | crate::protocol::Command::ClickId { .. }
                        | crate::protocol::Command::TypeId { .. }
                        | crate::protocol::Command::DomClick { .. }
                        | crate::protocol::Command::DomFill { .. }
                        | crate::protocol::Command::HoverId { .. }
                        | crate::protocol::Command::Drag { .. }
                        | crate::protocol::Command::UploadFiles { .. }
                        | crate::protocol::Command::DragId { .. })
                    {
                        controller.log_command(&cmd, false);
                        let _ = reply.send(crate::protocol::Response::Error {
                            message: "that tab is an app-internal page (New Tab / Settings); the agent cannot click or type there. Use browser_saved_links to read the user's accounts.".into(),
                        });
                        return;
                    }
                    if matches!(cmd, crate::protocol::Command::ListTabs) {
                        controller.log_command(&cmd, true);
                        let list = tab_snapshot(&titles, &urls, &closed, active);
                        let _ = reply.send(crate::protocol::Response::Tabs { tabs: list });
                        return;
                    }
                    if let crate::protocol::Command::CloseTab { index } = &cmd {
                        let open_count = closed.iter().filter(|c| !**c).count();
                        let valid = *index < tabs.len() && !closed[*index]
                            && (open_count > 1 || crate::policy::policy().allow_close_last_tab);
                        controller.log_command(&cmd, valid);
                        if !valid {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "cannot close that tab (out of range, already closed, or last tab; set allow_close_last_tab to override)".into(),
                            });
                            return;
                        }
                        closed[*index] = true;
                        tabs[*index].set_visible(false).ok();
                        tabs[*index].load_url("about:blank").ok();
                        if closed.iter().all(|c| *c) {
                            closed[*index] = false;
                            tabs[*index].load_url(newtab_url).ok();
                            urls[*index] = newtab_url.to_string();
                            titles[*index] = "New Tab".into();
                        }
                        if active == *index || closed[active] {
                            if let Some(next) = closed.iter().position(|c| !c) {
                                active = activate_tab(next, &tabs, &toolbar, &urls);
                            }
                        }
                        layout_cache.dirty = true;
                        refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                        let _ = reply.send(crate::protocol::Response::Ok {
                            message: format!("closed tab {}", *index),
                        });
                        return;
                    }
                    if let crate::protocol::Command::FocusTab { index } = &cmd {
                        controller.log_command(&cmd, *index < tabs.len() && !closed[*index]);
                        if *index < tabs.len() && !closed[*index] {
                            active = activate_tab(*index, &tabs, &toolbar, &urls);
                            layout_cache.dirty = true;
                            refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                            let _ = reply.send(crate::protocol::Response::Ok {
                                message: format!("focused tab {active}"),
                            });
                        } else {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "tab index out of range".into(),
                            });
                        }
                        return;
                    }
                    if let crate::protocol::Command::Navigate { url } = &cmd {
                        let allowed = crate::policy::policy().allow_url_navigation;
                        let target_url = if allowed { navigation_url(url) } else { None };
                        let valid = target_url.is_some();
                        controller.log_command(&cmd, valid);
                        if let Some(u) = target_url {
                            let _ = tabs[active].load_url(&u);
                            layout_cache.dirty = true;
                            let _ = toolbar.evaluate_script("window.__setStatus('')");
                            let _ = reply.send(crate::protocol::Response::Ok {
                                message: format!("navigating active tab to {u}"),
                            });
                        } else {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: if allowed {
                                    "URL could not be parsed".into()
                                } else {
                                    "URL navigation is disabled in agent-policy.json".into()
                                },
                            });
                        }
                        return;
                    }
                    if let crate::protocol::Command::NewTab { url } = &cmd {
                        let policy = crate::policy::policy();
                        controller.log_command(&cmd, policy.allow_new_tabs);
                        if !policy.allow_new_tabs {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "new tabs are disabled in agent-policy.json".into(),
                            });
                            return;
                        }
                        if url.is_some() && !policy.allow_url_navigation {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "URL navigation is disabled in agent-policy.json".into(),
                            });
                            return;
                        }
                        let target = match url.as_deref() {
                            Some(raw) => match navigation_url(raw) {
                                Some(u) => u,
                                None => {
                                    let _ = reply.send(crate::protocol::Response::Error {
                                        message: "URL could not be parsed".into(),
                                    });
                                    return;
                                }
                            },
                            None => newtab_url.to_string(),
                        };
                        let label = if target == newtab_url {
                            "New Tab".to_string()
                        } else {
                            target.clone()
                        };
                        let (next, reused) = if let Some(i) = closed.iter().position(|c| *c) {
                            (i, true)
                        } else {
                            // No free slot: create a real WebView instead of
                            // capping the number of tabs.
                            match build_tab(
                                &mut context, &window, &target, tabs.len(),
                                tab_proxy_template.clone(), tab_ipc_template.clone(),
                                &term_dir, &downloads, &logs,
                            ) {
                                Ok(tab) => {
                                    let i = tabs.len();
                                    tabs.push(tab);
                                    titles.push(label.clone());
                                    urls.push(target.clone());
                                    closed.push(false);
                                    agent_origin.push(true);
                                    (i, false)
                                }
                                Err(e) => {
                                    let _ = reply.send(crate::protocol::Response::Error {
                                        message: format!("could not create tab: {e}"),
                                    });
                                    return;
                                }
                            }
                        };
                        if reused {
                            closed[next] = false;
                            agent_origin[next] = true;
                            let _ = tabs[next].load_url(&target);
                            titles[next] = label;
                            urls[next] = target.clone();
                        }
                        controller.set_viewport(layout_bounds(
                            &dock, term_size, terminal_hidden, win_w, win_h,
                            &terminal, &divider, &rail, &model_panel, &model_divider, model_size, &toolbar, &tabs, &tab_strip, origin, scale,
                        ));
                        active = activate_tab(next, &tabs, &toolbar, &urls);
                        layout_cache.dirty = true;
                        refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                        let _ = reply.send(crate::protocol::Response::Ok {
                            message: format!("opened tab {next} at {target}"),
                        });
                        return;
                    }
                    if matches!(cmd, crate::protocol::Command::Back) {
                        controller.log_command(&cmd, true);
                        let _ = tabs[active].go_back();
                        layout_cache.dirty = true;
                        let _ = reply.send(crate::protocol::Response::Ok {
                            message: "went back".into(),
                        });
                        return;
                    }
                    if matches!(cmd, crate::protocol::Command::Forward) {
                        controller.log_command(&cmd, true);
                        let _ = tabs[active].go_forward();
                        layout_cache.dirty = true;
                        let _ = reply.send(crate::protocol::Response::Ok {
                            message: "went forward".into(),
                        });
                        return;
                    }
                    if matches!(cmd, crate::protocol::Command::Reload) {
                        controller.log_command(&cmd, true);
                        let _ = tabs[active].reload();
                        layout_cache.dirty = true;
                        let _ = reply.send(crate::protocol::Response::Ok {
                            message: "reloaded".into(),
                        });
                        return;
                    }
                    if let crate::protocol::Command::GetPolicy { reload } = &cmd {
                        controller.log_command(&cmd, true);
                        let current = if *reload {
                            crate::policy::reload_policy()
                        } else {
                            crate::policy::policy()
                        };
                        let _ = reply.send(crate::protocol::Response::Text {
                            text: current.as_json(),
                        });
                        return;
                    }
                    if matches!(cmd, crate::protocol::Command::ModelStatus) {
                        controller.log_command(&cmd, true);
                        let _ = reply.send(crate::protocol::Response::Text {
                            text: local_model.status(),
                        });
                        return;
                    }
                    if let crate::protocol::Command::ModelLoad { path } = &cmd {
                        let model = local_model.clone();
                        let target = path.clone();
                        let proxy = ui_proxy.clone();
                        std::thread::spawn(move || {
                            let result = model.load(&target);
                            let _ = proxy.send_event(crate::ipc::UserEvent::ModelLoaded {
                                result, reply: Some(reply),
                            });
                        });
                        return;
                    }
                    if let crate::protocol::Command::ModelUse { provider } = &cmd {
                        let result = local_model.use_provider(provider);
                        controller.log_command(&cmd, result.is_ok());
                        push_model_status(&model_panel, &local_model);
                        let _ = reply.send(match result {
                            Ok(msg) => crate::protocol::Response::Ok { message: msg },
                            Err(msg) => crate::protocol::Response::Error { message: msg },
                        });
                        return;
                    }
                    if matches!(cmd, crate::protocol::Command::ModelStop) {
                        let msg = local_model.stop();
                        controller.log_command(&cmd, true);
                        push_model_status(&model_panel, &local_model);
                        let _ = reply.send(crate::protocol::Response::Ok { message: msg });
                        return;
                    }
                    if let crate::protocol::Command::ResolveId { id, refresh } = &cmd {
                        controller.log_command(&cmd, true);
                        if !*refresh {
                            let stale = layout_cache.dirty
                                || layout_cache.tab != active
                                || layout_cache.url != urls[active];
                            let found = if stale { None } else {
                                layout_cache.entries.iter().find(|e| e.id == *id)
                                    .map(|e| (e.sx, e.sy))
                            };
                            let _ = reply.send(match found {
                                Some((x, y)) => crate::protocol::Response::Text {
                                    text: serde_json::json!({ "x": x, "y": y }).to_string(),
                                },
                                None => crate::protocol::Response::Error {
                                    message: "layout is stale; call browser_layout {refresh:true}".into(),
                                },
                            });
                            return;
                        }
                        let viewport = controller.viewport().clone();
                        let target_tab = active;
                        let slot = Arc::new(Mutex::new(Some(reply)));
                        let slot_cb = slot.clone();
                        let id_owned = id.clone();
                        if let Err(e) = tabs[target_tab].evaluate_script_with_callback(
                            &page_elements_js(),
                            move |text| {
                                if let Some(reply) = slot_cb.lock().unwrap().take() {
                                    let response = match resolve_id_from_scan(&text, &viewport, &id_owned) {
                                        Some((x, y)) => crate::protocol::Response::Text {
                                            text: serde_json::json!({ "x": x, "y": y }).to_string(),
                                        },
                                        None => crate::protocol::Response::Error {
                                            message: format!("unknown layout id: {id_owned}; call browser_layout"),
                                        },
                                    };
                                    let _ = reply.send(response);
                                }
                            },
                        ) {
                            if let Some(reply) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("ID resolution failed: {e}"),
                                });
                            }
                        }
                        return;
                    }
                    if let crate::protocol::Command::FilesDrawer { open } = &cmd {
                        controller.log_command(&cmd, true);
                        let now_open = match open {
                            Some(value) => *value,
                            None => !files_open[active],
                        };
                        files_open[active] = now_open;
                        let js = if now_open {
                            "window.__toggleFiles && window.__toggleFiles(true)"
                        } else {
                            "window.__toggleFiles && window.__toggleFiles(false)"
                        };
                        let _ = tabs[active].evaluate_script(js);
                        let _ = reply.send(crate::protocol::Response::Ok {
                            message: "shared files drawer toggled".into(),
                        });
                        return;
                    }
                    if let crate::protocol::Command::Download { url, filename } = &cmd {
                        let policy = crate::policy::policy();
                        controller.log_command(&cmd, policy.allow_url_navigation);
                        if !policy.allow_url_navigation {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "URL navigation is disabled in agent-policy.json".into(),
                            });
                            return;
                        }
                        let target = match navigation_url(url) {
                            Some(u) => u,
                            None => {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: "URL could not be parsed".into(),
                                });
                                return;
                            }
                        };
                        let suggested = filename.clone().unwrap_or_else(|| {
                            url::Url::parse(&target).ok()
                                .and_then(|u| u.path_segments().and_then(|s| s.last()).map(|s| s.to_string()))
                                .unwrap_or_else(|| "download".to_string())
                        });
                        let path = downloads.join(safe_image_filename(&suggested));
                        let target_path = path.clone();
                        let log_dir = logs.clone();
                        let dl_url = target.clone();
                        match WebViewBuilder::new_with_web_context(&mut context)
                            .with_bounds(rect(0, 0, 1, 1))
                            .with_url("about:blank")
                            .with_download_started_handler(move |_url, p| {
                                *p = target_path.clone();
                                true
                            })
                            .with_download_completed_handler(move |url, p, ok| {
                                let line = format!("{}\n", serde_json::json!({
                                    "url": url,
                                    "path": p.as_ref().map(|p| p.to_string_lossy().to_string()),
                                    "ok": ok,
                                }));
                                let _ = fs::OpenOptions::new().create(true).append(true)
                                    .open(log_dir.join("downloads.jsonl"))
                                    .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
                            })
                            .build_as_child(&window)
                        {
                            Ok(view) => {
                                let _ = view.load_url(&dl_url);
                                download_views.push(view);
                                let text = serde_json::json!({
                                    "ok": true,
                                    "path": path.to_string_lossy(),
                                    "status": "download_started",
                                }).to_string();
                                let _ = reply.send(crate::protocol::Response::Text { text });
                            }
                            Err(e) => {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("could not start download: {e}"),
                                });
                            }
                        }
                        return;
                    }
                    if let crate::protocol::Command::SaveImage { id, filename } = &cmd {
                        let index = id.strip_prefix('e')
                            .and_then(|s| s.parse::<usize>().ok())
                            .map(|n| n.saturating_sub(1))
                            .or_else(|| id.parse::<usize>().ok())
                            .unwrap_or(0);
                        let requested_name = filename.clone().unwrap_or_default();
                        let js = save_image_js(index, &requested_name);
                        controller.log_command(&cmd, true);
                        let out_dir = downloads.clone();
                        let slot = Arc::new(Mutex::new(Some(reply)));
                        let slot_cb = slot.clone();
                        if let Err(e) = tabs[active].evaluate_script_with_callback(&js, move |value| {
                            if let Some(reply) = slot_cb.lock().unwrap().take() {
                                let mut parsed: serde_json::Value =
                                    serde_json::from_str(&value).unwrap_or(serde_json::Value::Null);
                                if let serde_json::Value::String(inner) = &parsed {
                                    parsed = serde_json::from_str(inner)
                                        .unwrap_or(serde_json::Value::Null);
                                }
                                if parsed.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                                    let reason = parsed.get("reason").and_then(|v| v.as_str())
                                        .unwrap_or("export_failed");
                                    let detail = parsed.get("message").and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let _ = reply.send(crate::protocol::Response::Error {
                                        message: format!("image export failed: {reason}{}",
                                            if detail.is_empty() { String::new() } else { format!(" ({detail})") }),
                                    });
                                    return;
                                }
                                let data = parsed.get("data").and_then(|v| v.as_str()).unwrap_or("");
                                match decode_base64(data) {
                                    Some(bytes) => {
                                        let suggested = parsed.get("name").and_then(|v| v.as_str())
                                            .unwrap_or("image.png");
                                        let name = if requested_name.trim().is_empty() {
                                            suggested
                                        } else {
                                            &requested_name
                                        };
                                        let path = out_dir.join(safe_image_filename(name));
                                        match std::fs::write(&path, &bytes) {
                                            Ok(()) => {
                                                let text = serde_json::json!({
                                                    "ok": true,
                                                    "path": path.to_string_lossy(),
                                                    "bytes": bytes.len(),
                                                }).to_string();
                                                let _ = reply.send(crate::protocol::Response::Text { text });
                                            }
                                            Err(e) => {
                                                let _ = reply.send(crate::protocol::Response::Error {
                                                    message: format!("could not write image: {e}"),
                                                });
                                            }
                                        }
                                    }
                                    None => {
                                        let _ = reply.send(crate::protocol::Response::Error {
                                            message: "image data was empty or malformed".into(),
                                        });
                                    }
                                }
                            }
                        }) {
                            if let Some(reply) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("image export failed: {e}"),
                                });
                            }
                        }
                        return;
                    }
                    if let crate::protocol::Command::SavedLinks { query } = &cmd {
                        controller.log_command(&cmd, true);
                        let links = crate::saved_links::load(&crate::saved_links::saved_links_path());
                        let needle = query.as_deref().map(|q| q.trim().to_lowercase())
                            .filter(|q| !q.is_empty());
                        let matched: Vec<&crate::saved_links::SavedLink> = links.iter()
                            .filter(|l| match &needle {
                                Some(n) => l.label.to_lowercase().contains(n)
                                    || l.url.to_lowercase().contains(n),
                                None => true,
                            })
                            .collect();
                        let text = serde_json::json!({
                            "count": matched.len(),
                            "total": links.len(),
                            "links": matched,
                        }).to_string();
                        let _ = reply.send(crate::protocol::Response::Text { text });
                        return;
                    }
                    if let crate::protocol::Command::DomFill { id, target, text } = &cmd {
                        let stale = layout_cache.dirty
                            || layout_cache.tab != active
                            || layout_cache.url != urls[active];
                        if id.is_some() && stale {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "layout is stale; call browser_layout {refresh:true}".into(),
                            });
                            return;
                        }
                        let index = match id.as_deref() {
                            Some(id_str) => {
                                match layout_cache.entries.iter().position(|e| e.id == id_str) {
                                    Some(pos) => Some(pos),
                                    None => {
                                        let _ = reply.send(crate::protocol::Response::Error {
                                            message: format!("unknown layout id: {id_str}; call browser_layout"),
                                        });
                                        return;
                                    }
                                }
                            }
                            None => None,
                        };
                        let js = dom_fill_js(index, target.as_deref().unwrap_or(""), text);
                        controller.log_command(&cmd, true);
                        let slot = Arc::new(Mutex::new(Some(reply)));
                        let slot_cb = slot.clone();
                        if let Err(e) = tabs[active].evaluate_script_with_callback(&js, move |value| {
                            if let Some(reply) = slot_cb.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Text {
                                    text: value.to_string(),
                                });
                            }
                        }) {
                            if let Some(reply) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("DOM fill failed: {e}"),
                                });
                            }
                        }
                        return;
                    }
                    if let crate::protocol::Command::HoverId { id } = &cmd {
                        let stale = layout_cache.dirty
                            || layout_cache.tab != active
                            || layout_cache.url != urls[active];
                        controller.log_command(&cmd, !stale);
                        if stale {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "layout is stale; call browser_layout {refresh:true}".into(),
                            });
                            return;
                        }
                        match layout_cache.entries.iter().find(|e| e.id == *id).cloned() {
                            Some(el) => {
                                let result = controller.execute(
                                    &crate::protocol::Command::Move { x: el.sx, y: el.sy },
                                    &tabs[active], false,
                                );
                                layout_cache.dirty = true;
                                let _ = reply.send(match result {
                                    crate::protocol::Response::Error { message } => {
                                        crate::protocol::Response::Error { message }
                                    }
                                    _ => crate::protocol::Response::Ok {
                                        message: format!("hovered {id}; call browser_layout {{refresh:true}}"),
                                    },
                                });
                            }
                            None => {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("unknown layout id: {id}; call browser_layout"),
                                });
                            }
                        }
                        return;
                    }
                    if let crate::protocol::Command::Dock { mode } = &cmd {
                        let valid = matches!(mode.as_str(), "left" | "bottom" | "toggle");
                        controller.log_command(&cmd, valid);
                        if !valid {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "dock must be left, bottom, or toggle".into(),
                            });
                            return;
                        }
                        let _ = ui_proxy.send_event(crate::ipc::UserEvent::SetDock { mode: mode.clone() });
                        let _ = reply.send(crate::protocol::Response::Ok { message: "dock requested".into() });
                        return;
                    }
                    // Even with unrestricted coordinates, harness chrome stays
                    // user-only: terminal, window header, tab strip, model panel.
                    // Drags check both endpoints so neither may start or end in
                    // chrome. Page-space drags are exempt: their coordinates are
                    // page pixels (not screen pixels) and the synthetic drag is
                    // confined to the page DOM — the screen chrome check would
                    // misread them, and the in-page password probe still guards
                    // the endpoints.
                    let page_drag = matches!(&cmd,
                        crate::protocol::Command::Drag { space: Some(s), .. } if s == "page");
                    let mut chrome_points = Vec::new();
                    if !page_drag {
                        if let Some((x, y)) = crate::protocol::action_point(&cmd) {
                            chrome_points.push((x, y));
                        }
                        if let Some((x, y)) = crate::protocol::action_point_secondary(&cmd) {
                            chrome_points.push((x, y));
                        }
                    }
                    if !chrome_points.is_empty() {
                        let v = controller.viewport();
                        if crate::policy::policy().allow_outside_viewport {
                            let rects = harness_chrome_rects(
                                &dock, term_size, win_w, win_h, model_size, origin, scale,
                            );
                            if chrome_points.iter().any(|(x, y)| {
                                !v.contains(*x, *y) && rects.iter().any(|r| r.contains(*x, *y))
                            }) {
                                controller.log_command(&cmd, false);
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: "that coordinate is in harness chrome; use page or toolbar tools".into(),
                                });
                                return;
                            }
                        }
                    }
                    // Virtual cursor follows every agent pointer action.
                    if let Some((x, y)) = crate::protocol::action_point(&cmd) {
                        let v = controller.viewport();
                        let fx = (x as i64 - v.x as i64) as f64 / v.width.max(1) as f64;
                        let fy = (y as i64 - v.y as i64) as f64 / v.height.max(1) as f64;
                        let _ = tabs[active].evaluate_script(&agent_cursor_js(fx, fy));
                    }
                    if matches!(cmd, crate::protocol::Command::Scroll { .. }) {
                        layout_cache.dirty = true;
                    }
                    if let crate::protocol::Command::ScrollDom { dx, dy } = &cmd {
                        let js = format!("window.scrollBy({dx},{dy});");
                        let ok = tabs[active].evaluate_script(&js).is_ok();
                        layout_cache.dirty = true;
                        controller.log_command(&cmd, ok);
                        let _ = reply.send(if ok {
                            crate::protocol::Response::Ok { message: "scrolled DOM".into() }
                        } else {
                            crate::protocol::Response::Error { message: "DOM scroll failed".into() }
                        });
                        return;
                    }
                    if let crate::protocol::Command::Layout { refresh } = &cmd {
                        let valid = !refresh && !layout_cache.dirty
                            && layout_cache.tab == active
                            && layout_cache.url == urls[active];
                        if valid {
                            controller.log_command(&cmd, true);
                            let _ = reply.send(crate::protocol::Response::Text {
                                text: layout_json(&layout_cache),
                            });
                            return;
                        }
                        let target_tab = active;
                        let slot = Arc::new(Mutex::new(Some(("layout".to_string(), reply, target_tab))));
                        let slot_cb = slot.clone();
                        let proxy_cb = ui_proxy.clone();
                        if let Err(e) = tabs[target_tab].evaluate_script_with_callback(
                            &page_elements_js(), move |text| {
                                if let Some((kind, reply, tab)) = slot_cb.lock().unwrap().take() {
                                    let _ = proxy_cb.send_event(crate::ipc::UserEvent::PageQueryResult {
                                        kind, text, reply, tab,
                                    });
                                }
                            },
                        ) {
                            if let Some((_, reply, _)) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("layout scan failed: {e}"),
                                });
                            }
                        }
                        return;
                    }

                    let mut pending_type: Option<String> = None;
                    let mut resolved_id: Option<String> = None;
                    let mut resolved_point: Option<(i32, i32)> = None;
                    let mut is_dom_click = false;
                    let mut click_verify: Option<bool> = None;
                    if let crate::protocol::Command::ClickId { id, verify } = &cmd {
                        resolved_id = Some(id.clone());
                        click_verify = *verify;
                    }
                    if let crate::protocol::Command::DomClick { id, verify } = &cmd {
                        resolved_id = Some(id.clone());
                        is_dom_click = true;
                        click_verify = *verify;
                    }
                    if let crate::protocol::Command::TypeId { id, text } = &cmd {
                        resolved_id = Some(id.clone());
                        pending_type = Some(text.clone());
                    }
                    if let Some(id) = resolved_id {
                        if layout_cache.dirty
                            || layout_cache.tab != active
                            || layout_cache.url != urls[active]
                        {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "layout is stale; call browser_layout {refresh:true}".into(),
                            });
                            return;
                        }
                        let found = layout_cache.entries.iter().find(|e| e.id == id).cloned();
                        match found {
                            Some(el) => {
                                resolved_point = Some((el.sx, el.sy));
                                if !is_dom_click {
                                    cmd = crate::protocol::Command::Click {
                                        x: el.sx,
                                        y: el.sy,
                                        button: crate::protocol::MouseButton::Left,
                                        verify: click_verify,
                                    };
                                }
                            }
                            None => {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("unknown layout id: {id}; call browser_layout"),
                                });
                                return;
                            }
                        }
                    }

                    let query = match &cmd {
                        crate::protocol::Command::PageText => Some(("page_text", page_text_js())),
                        crate::protocol::Command::PageState => Some(("page_state", page_state_js())),
                        crate::protocol::Command::PageElements => Some(("page_elements", page_elements_js())),
                        crate::protocol::Command::ScrollIntoView { text } => {
                            Some(("scroll_into_view", scroll_into_view_js(text)))
                        }
                        crate::protocol::Command::VerifyText { text } => {
                            Some(("verify_text", verify_type_js(text)))
                        }
                        _ => None,
                    };
                    // Element-region screenshots: resolve the layout ID to a
                    // physical rectangle so the agent captures one element
                    // (canvas, video preview, modal) instead of the full window.
                    let shot_rewrite = if let crate::protocol::Command::Screenshot {
                        id: Some(el_id), region: None, path, full_quality,
                    } = &cmd
                    {
                        if layout_cache.dirty
                            || layout_cache.tab != active
                            || layout_cache.url != urls[active]
                        {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "layout is stale; call browser_layout {refresh:true}".into(),
                            });
                            return;
                        }
                        match layout_cache.entries.iter().find(|e| e.id == *el_id) {
                            Some(el) => {
                                let v = controller.viewport();
                                let rx = (el.sx - el.w / 2).max(v.x);
                                let ry = (el.sy - el.h / 2).max(v.y);
                                let x2 = (el.sx + el.w / 2).min(v.x + v.width);
                                let y2 = (el.sy + el.h / 2).min(v.y + v.height);
                                let rw = (x2 - rx).max(0) as u32;
                                let rh = (y2 - ry).max(0) as u32;
                                if rw == 0 || rh == 0 {
                                    let _ = reply.send(crate::protocol::Response::Error {
                                        message: "element is outside the visible viewport".into(),
                                    });
                                    return;
                                }
                                Some((path.clone(), *full_quality, rx, ry, rw, rh))
                            }
                            None => {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("unknown layout id: {el_id}; call browser_layout"),
                                });
                                return;
                            }
                        }
                    } else {
                        None
                    };
                    if let Some((shot_path, fq, rx, ry, rw, rh)) = shot_rewrite {
                        cmd = crate::protocol::Command::Screenshot {
                            path: shot_path,
                            id: None,
                            region: Some(crate::protocol::ScreenshotRegion {
                                x: rx, y: ry, width: rw, height: rh,
                            }),
                            full_quality: fq,
                        };
                    }
                    // verify:true clicks report whether the page actually
                    // changed. They run as an in-page DOM click (same point or
                    // element) followed by a fingerprint compare, so the result
                    // carries a true pre-click baseline in one evaluation.
                    let verify_click = match &cmd {
                        crate::protocol::Command::Click { verify: Some(true), x, y, .. } => {
                            let v = controller.viewport();
                            Some(VerifyTarget::Point(*x - v.x, *y - v.y))
                        }
                        crate::protocol::Command::DomClick { id, verify: Some(true) } => {
                            layout_cache
                                .entries
                                .iter()
                                .position(|e| e.id == *id)
                                .map(VerifyTarget::Index)
                        }
                        _ => None,
                    };
                    if let Some(target) = verify_click {
                        // Screen point for a possible OS-mouse retry if the
                        // DOM click provably had no effect (see callback).
                        let retry_point = match target {
                            VerifyTarget::Index(_) => resolved_point,
                            VerifyTarget::Point(rx, ry) => {
                                let v = controller.viewport();
                                Some((v.x + rx, v.y + ry))
                            }
                        };
                        let js = match target {
                            VerifyTarget::Index(i) => dom_click_verify_js(Some(i), 0, 0),
                            VerifyTarget::Point(rx, ry) => dom_click_verify_js(None, rx, ry),
                        };
                        controller.log_command(&cmd, true);
                        let slot = Arc::new(Mutex::new(Some(reply)));
                        let slot_cb = slot.clone();
                        let proxy_cb = ui_proxy.clone();
                        let active_tab = active;
                        if let Err(e) = tabs[active].evaluate_script_with_callback(&js, move |value| {
                            // Guarded fallback: only an ok-but-unchanged click
                            // on a non-submit, non-link target may retry via
                            // the OS mouse — and only after a settle
                            // re-fingerprint still matches the pre-click one
                            // (VerifyClickSettle handler). Submit/link targets
                            // are never auto-retried (double-activation risk).
                            let parsed = script_json_value(&value);
                            let eligible = retry_point.is_some()
                                && matches!(&parsed, Some(v)
                                    if v.get("ok").and_then(|o| o.as_bool()) == Some(true)
                                        && v.get("changed").and_then(|c| c.as_bool()) == Some(false)
                                        && v.get("kind").and_then(|k| k.as_str()) == Some("other"));
                            let reply = slot_cb.lock().unwrap().take();
                            let Some(reply) = reply else { return };
                            if !eligible {
                                let _ = reply.send(crate::protocol::Response::Text {
                                    text: value.to_string(),
                                });
                                return;
                            }
                            let fp_before = parsed
                                .as_ref()
                                .and_then(|v| v.get("fp_before"))
                                .and_then(|f| f.as_str())
                                .unwrap_or("")
                                .to_string();
                            let ev = crate::ipc::UserEvent::VerifyClickSettle {
                                text: value.to_string(),
                                fp_before,
                                retry_point: retry_point.unwrap(),
                                reply,
                                tab: active_tab,
                            };
                            if let Err(closed) = proxy_cb.send_event(ev) {
                                if let crate::ipc::UserEvent::VerifyClickSettle { reply, text, .. } =
                                    closed.0
                                {
                                    let _ = reply.send(crate::protocol::Response::Text { text });
                                }
                            }
                        }) {
                            if let Some(reply) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("verify click failed: {e}"),
                                });
                            }
                        }
                        return;
                    }
                    // Synthetic in-page drags: element-to-element or page-space
                    // coordinates. No OS cursor; the page's own handlers react.
                    // Password fields at either endpoint are refused in-page.
                    if let crate::protocol::Command::DragId { from, to, steps } = &cmd {
                        if layout_cache.dirty
                            || layout_cache.tab != active
                            || layout_cache.url != urls[active]
                        {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "layout is stale; call browser_layout {refresh:true}".into(),
                            });
                            return;
                        }
                        let resolve = |id: &String| -> Option<usize> {
                            layout_cache.entries.iter().position(|e| e.id == *id)
                        };
                        match (resolve(from), resolve(to)) {
                            (Some(fi), Some(ti)) => {
                                controller.log_command(&cmd, true);
                                let js = dom_drag_js(Some(fi), Some(ti), steps.unwrap_or(10), None);
                                let slot = Arc::new(Mutex::new(Some(reply)));
                                let slot_cb = slot.clone();
                                if let Err(e) = tabs[active].evaluate_script_with_callback(&js, move |value| {
                                    if let Some(reply) = slot_cb.lock().unwrap().take() {
                                        let _ = reply.send(crate::protocol::Response::Text {
                                            text: value.to_string(),
                                        });
                                    }
                                }) {
                                    if let Some(reply) = slot.lock().unwrap().take() {
                                        let _ = reply.send(crate::protocol::Response::Error {
                                            message: format!("drag failed: {e}"),
                                        });
                                    }
                                }
                            }
                            _ => {
                                controller.log_command(&cmd, false);
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: "unknown layout id; call browser_layout".into(),
                                });
                            }
                        }
                        return;
                    }
                    if let crate::protocol::Command::Drag {
                        space: Some(space), from_x, from_y, to_x, to_y, steps, ..
                    } = &cmd
                    {
                        if space != "page" {
                            // fall through to the OS path below
                        } else {
                            controller.log_command(&cmd, true);
                            let js = dom_drag_js(
                                None,
                                None,
                                steps.unwrap_or(10),
                                Some((*from_x as f64, *from_y as f64, *to_x as f64, *to_y as f64)),
                            );
                            let slot = Arc::new(Mutex::new(Some(reply)));
                            let slot_cb = slot.clone();
                            if let Err(e) = tabs[active].evaluate_script_with_callback(&js, move |value| {
                                if let Some(reply) = slot_cb.lock().unwrap().take() {
                                    let _ = reply.send(crate::protocol::Response::Text {
                                        text: value.to_string(),
                                    });
                                }
                            }) {
                                if let Some(reply) = slot.lock().unwrap().take() {
                                    let _ = reply.send(crate::protocol::Response::Error {
                                        message: format!("drag failed: {e}"),
                                    });
                                }
                            }
                            return;
                        }
                    }
                    // Attach local files to the page file input without the
                    // native picker: read bytes here, hand them to the page
                    // as DataTransfer files, fire input+change.
                    if let crate::protocol::Command::UploadFiles { paths, selector } = &cmd {
                        let sel = selector
                            .clone()
                            .unwrap_or_else(|| "input[type=file]".to_string());
                        let mut files: Vec<(String, String, String)> = Vec::new();
                        let mut read_error: Option<String> = None;
                        for p in paths {
                            let path = std::path::Path::new(p);
                            match std::fs::metadata(path) {
                                Ok(md) if md.is_file() => {
                                    if md.len() > 200 * 1024 * 1024 {
                                        read_error = Some(format!("file too large (>200MB): {p}"));
                                        break;
                                    }
                                    match std::fs::read(path) {
                                        Ok(bytes) => {
                                            let name = path
                                                .file_name()
                                                .map(|n| n.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| "file".into());
                                            files.push((
                                                name,
                                                mime_for_path(path).into(),
                                                b64_encode(&bytes),
                                            ));
                                        }
                                        Err(e) => {
                                            read_error = Some(format!("cannot read {p}: {e}"));
                                            break;
                                        }
                                    }
                                }
                                Ok(_) => {
                                    read_error = Some(format!("not a file: {p}"));
                                    break;
                                }
                                Err(e) => {
                                    read_error = Some(format!("cannot access {p}: {e}"));
                                    break;
                                }
                            }
                        }
                        if let Some(msg) = read_error {
                            controller.log_command(&cmd, false);
                            let _ = reply.send(crate::protocol::Response::Error { message: msg });
                            return;
                        }
                        if files.is_empty() {
                            controller.log_command(&cmd, false);
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "no files to upload".into(),
                            });
                            return;
                        }
                        controller.log_command(&cmd, true);
                        let js = upload_files_js(&sel, &files);
                        let slot = Arc::new(Mutex::new(Some(reply)));
                        let slot_cb = slot.clone();
                        if let Err(e) = tabs[active].evaluate_script_with_callback(&js, move |value| {
                            if let Some(reply) = slot_cb.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Text {
                                    text: value.to_string(),
                                });
                            }
                        }) {
                            if let Some(reply) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("upload failed: {e}"),
                                });
                            }
                        }
                        return;
                    }
                    // Scroll a cached layout element into centre view.
                    if let crate::protocol::Command::ScrollTo { id } = &cmd {
                        if layout_cache.dirty
                            || layout_cache.tab != active
                            || layout_cache.url != urls[active]
                        {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "layout is stale; call browser_layout {refresh:true}".into(),
                            });
                            return;
                        }
                        match layout_cache.entries.iter().position(|e| e.id == *id) {
                            Some(i) => {
                                controller.log_command(&cmd, true);
                                let js = scroll_to_js(i);
                                if tabs[active].evaluate_script(&js).is_ok() {
                                    let _ = reply.send(crate::protocol::Response::Ok {
                                        message: format!("scrolled to {id}"),
                                    });
                                } else {
                                    let _ = reply.send(crate::protocol::Response::Error {
                                        message: format!("could not scroll to {id}"),
                                    });
                                }
                            }
                            None => {
                                controller.log_command(&cmd, false);
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("unknown layout id: {id}; call browser_layout"),
                                });
                            }
                        }
                        return;
                    }
                    if let Some((kind, js)) = query {
                        if kind == "scroll_into_view" { layout_cache.dirty = true; }
                        let target_tab = active;
                        controller.log_command(&cmd, true);
                        let slot = Arc::new(Mutex::new(Some((kind.to_string(), reply, target_tab))));
                        let slot_cb = slot.clone();
                        let proxy_cb = ui_proxy.clone();
                        if let Err(e) = tabs[target_tab].evaluate_script_with_callback(&js, move |text| {
                            if let Some((kind, reply, tab)) = slot_cb.lock().unwrap().take() {
                                let _ = proxy_cb.send_event(crate::ipc::UserEvent::PageQueryResult {
                                    kind, text, reply, tab,
                                });
                            }
                        }) {
                            if let Some((_, reply, _)) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("page query failed: {e}"),
                                });
                            }
                        }
                        return;
                    }
                    // A deliberate click outside the page has no page element
                    // to inspect, so the fail-closed password check would
                    // refuse it. Skip that check for outside clicks; password
                    // fields inside the page are still protected.
                    let outside_click = matches!(cmd, crate::protocol::Command::Click { x, y, .. }
                        if crate::policy::policy().allow_outside_viewport
                            && !controller.viewport().contains(x, y));
                    let key_writes = matches!(&cmd,
                        crate::protocol::Command::Key { key }
                            if crate::control::key_produces_text(key));
                    let needs_check = (matches!(cmd,
                        crate::protocol::Command::Click { .. }
                            | crate::protocol::Command::Type { .. }
                            | crate::protocol::Command::DomClick { .. }
                            | crate::protocol::Command::Drag { .. })
                        || key_writes)
                        && !outside_click;
                    if needs_check {
                        let relative = match &cmd {
                            crate::protocol::Command::Click { x, y, .. } => {
                                let v = controller.viewport();
                                Some((((*x as i64 - v.x as i64).clamp(i32::MIN as i64, i32::MAX as i64)) as i32,
                                      ((*y as i64 - v.y as i64).clamp(i32::MIN as i64, i32::MAX as i64)) as i32))
                            }
                            crate::protocol::Command::DomClick { .. } => resolved_point.map(|(x, y)| {
                                let v = controller.viewport();
                                (((x as i64 - v.x as i64).clamp(i32::MIN as i64, i32::MAX as i64)) as i32,
                                 ((y as i64 - v.y as i64).clamp(i32::MIN as i64, i32::MAX as i64)) as i32)
                            }),
                            _ => None,
                        };
                        let js = match &cmd {
                            // Drags touch both endpoints: check them together
                            // so neither a password value dragged out nor a
                            // drop into a password field can slip through.
                            crate::protocol::Command::Drag { from_x, from_y, to_x, to_y, .. } => {
                                let v = controller.viewport();
                                let rel = |x: &i32, y: &i32| {
                                    (((*x as i64 - v.x as i64).clamp(i32::MIN as i64, i32::MAX as i64)) as i32,
                                     ((*y as i64 - v.y as i64).clamp(i32::MIN as i64, i32::MAX as i64)) as i32)
                                };
                                crate::control::Controller::password_check_js_points(&[
                                    rel(from_x, from_y), rel(to_x, to_y),
                                ])
                            }
                            _ => crate::control::Controller::password_check_js(relative),
                        };
                        let target_tab = active;
                        let slot = Arc::new(Mutex::new(Some((cmd, reply))));
                        let slot_cb = slot.clone();
                        let proxy_cb = ui_proxy.clone();
                        if let Err(e) = tabs[target_tab].evaluate_script_with_callback(&js, move |value| {
                            if let Some((cmd, reply)) = slot_cb.lock().unwrap().take() {
                                let _ = proxy_cb.send_event(crate::ipc::UserEvent::PasswordChecked {
                                    cmd, reply, is_password: value.contains("true"), tab: target_tab,
                                    then_type: pending_type.clone(),
                                });
                            }
                        }) {
                            if let Some((_, reply)) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("password check failed: {e}"),
                                });
                            }
                        }
                    } else {
                        let response = controller.execute(&cmd, &tabs[active], false);
                        let _ = reply.send(response);
                    }
                }
                crate::ipc::UserEvent::PasswordChecked { cmd, reply, is_password, tab, then_type } => {
                    if tab != active {
                        let _ = reply.send(crate::protocol::Response::Error {
                            message: "tab changed during safety check; action cancelled".into(),
                        });
                        return;
                    }
                    // DOM clicks report the in-page result honestly: the
                    // password gate above has already run, and the click JS
                    // result (ok:true only when the element existed and was
                    // clicked) decides success — never unconditional "clicked".
                    if let crate::protocol::Command::DomClick { id, .. } = &cmd {
                        if is_password && !crate::policy::policy().allow_password_entry {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: "refused: password field".into(),
                            });
                            return;
                        }
                        let index = layout_cache
                            .entries
                            .iter()
                            .position(|e| e.id == *id)
                            .or_else(|| {
                                id.strip_prefix('e')
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .map(|n| n.saturating_sub(1))
                            });
                        let Some(i) = index else {
                            let _ = reply.send(crate::protocol::Response::Error {
                                message: format!("could not click {id} in DOM (no element or refused)"),
                            });
                            return;
                        };
                        controller.log_command(&cmd, true);
                        let js = dom_click_js(i);
                        let slot = Arc::new(Mutex::new(Some(reply)));
                        let slot_cb = slot.clone();
                        let id_cb = id.clone();
                        if let Err(e) = tabs[tab].evaluate_script_with_callback(&js, move |value| {
                            if let Some(reply) = slot_cb.lock().unwrap().take() {
                                let _ = reply.send(if crate::control::dom_click_succeeded(&value) {
                                    crate::protocol::Response::Ok {
                                        message: format!("clicked {id_cb} in DOM"),
                                    }
                                } else {
                                    crate::protocol::Response::Error {
                                        message: format!("could not click {id_cb} in DOM (no element or refused)"),
                                    }
                                });
                            }
                        }) {
                            if let Some(reply) = slot.lock().unwrap().take() {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: format!("could not click {id} in DOM (no element or refused): {e}"),
                                });
                            }
                        }
                        return;
                    }
                    let response = controller.execute(&cmd, &tabs[tab], is_password);
                    let failed = matches!(response, crate::protocol::Response::Error { .. });
                    if !failed {
                        if let Some(text) = then_type {
                            // The click may have just focused a password field.
                            // Re-check the active element before typing instead
                            // of reusing the pre-click classification.
                            let slot = Arc::new(Mutex::new(Some((
                                crate::protocol::Command::Type { text }, reply,
                            ))));
                            let slot_cb = slot.clone();
                            let proxy_cb = ui_proxy.clone();
                            let js = crate::control::Controller::password_check_js(None);
                            if let Err(e) = tabs[tab].evaluate_script_with_callback(&js, move |value| {
                                if let Some((cmd, reply)) = slot_cb.lock().unwrap().take() {
                                    let _ = proxy_cb.send_event(crate::ipc::UserEvent::PasswordChecked {
                                        cmd, reply, is_password: value.contains("true"),
                                        tab, then_type: None,
                                    });
                                }
                            }) {
                                if let Some((_, reply)) = slot.lock().unwrap().take() {
                                    let _ = reply.send(crate::protocol::Response::Error {
                                        message: format!("password check failed: {e}"),
                                    });
                                }
                            }
                            return;
                        }
                    }
                    let _ = reply.send(response);
                }
                crate::ipc::UserEvent::BrowserAction { kind, value, tab } => {
                    let target = tab.unwrap_or(active).min(tabs.len() - 1);
                    match kind.as_str() {
                        "navigate" => {
                            let raw = value.unwrap_or_default();
                            if let Some(u) = navigation_url(&raw) {
                                let _ = tabs[target].load_url(&u);
                                let _ = toolbar.evaluate_script("window.__setStatus('')");
                            } else {
                                let _ = toolbar.evaluate_script("window.__setStatus('Invalid URL')");
                            }
                        }
                        "back" => { let _ = tabs[target].go_back(); }
                        "forward" => { let _ = tabs[target].go_forward(); }
                        "reload" => { let _ = tabs[target].reload(); }
                        "home" => { let _ = tabs[target].load_url(newtab_url); }
                        "files_toggle" => {
                            files_open[target] = !files_open[target];
                            let _ = tabs[target].evaluate_script("window.__toggleFiles && window.__toggleFiles()");
                        }
                        "files_list" => {
                            let rel = value.unwrap_or_default();
                            let js = files_list_json(&rel);
                            let _ = tabs[target].evaluate_script(&format!("window.__setFiles({js})"));
                        }
                        "files_read" => {
                            let rel = value.unwrap_or_default();
                            let js = files_read_json(&rel);
                            let _ = tabs[target].evaluate_script(&format!("window.__setFilePreview({js})"));
                        }
                        "files_drop" => {
                            let js = files_save_json(&value.unwrap_or_default());
                            let _ = tabs[target].evaluate_script(&format!("window.__setFiles({js})"));
                        }
                        "settings_open" => {
                            // Focus an existing Settings tab, else open one.
                            let existing = (0..tabs.len())
                                .find(|&i| !closed[i] && urls[i] == settings_url);
                            let next = match existing {
                                Some(i) => i,
                                None => {
                                    let next = if let Some(i) = closed.iter().position(|c| *c) {
                                        tabs[i].load_url(settings_url).ok();
                                        urls[i] = settings_url.to_string();
                                        titles[i] = "Settings".into();
                                        closed[i] = false;
                                        agent_origin[i] = false;
                                        i
                                    } else {
                                        match build_tab(
                                            &mut context, &window, settings_url, tabs.len(),
                                            tab_proxy_template.clone(), tab_ipc_template.clone(),
                                            &term_dir, &downloads, &logs,
                                        ) {
                                            Ok(tab) => {
                                                let i = tabs.len();
                                                let _ = tab.set_visible(true);
                                                tabs.push(tab);
                                                titles.push("Settings".into());
                                                urls.push(settings_url.to_string());
                                                closed.push(false);
                                                agent_origin.push(false);
                                                i
                                            }
                                            Err(e) => {
                                                eprintln!("agent-browser: could not create settings tab: {e}");
                                                return;
                                            }
                                        }
                                    };
                                    next
                                }
                            };
                            controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                                &terminal, &divider, &rail, &model_panel, &model_divider, model_size,
                                &toolbar, &tabs, &tab_strip, origin, scale));
                            active = activate_tab(next, &tabs, &toolbar, &urls);
                            layout_cache.dirty = true;
                            refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                        }
                        "settings_save" => {
                            let raw = value.unwrap_or_default();
                            let parsed: Result<Vec<crate::saved_links::SavedLink>, _> =
                                serde_json::from_str(&raw);
                            match parsed {
                                Ok(links) => {
                                    let path = crate::saved_links::saved_links_path();
                                    match crate::saved_links::save(&path, &links) {
                                        Ok(stored) => {
                                            // Keep every open app page in sync (settings
                                            // rows + New Tab chips) without a reload.
                                            if let Ok(js) = serde_json::to_string(&stored) {
                                                for i in 0..tabs.len() {
                                                    if closed[i] { continue; }
                                                    if urls[i] == newtab_url || urls[i] == settings_url {
                                                        let _ = tabs[i].evaluate_script(&format!(
                                                            "window.__setSavedLinks && window.__setSavedLinks({js})"));
                                                    }
                                                }
                                            }
                                            let ok = format!(
                                                "window.__setSaveStatus && window.__setSaveStatus('Saved {} link{}', true); \
                                                 window.__setSaveBanner && window.__setSaveBanner('Saved {} link{} — your New Tab shortcuts and the agent can now use them.', true)",
                                                stored.len(), if stored.len() == 1 { "" } else { "s" },
                                                stored.len(), if stored.len() == 1 { "" } else { "s" });
                                            let _ = tabs[target].evaluate_script(&ok);
                                            let _ = toolbar.evaluate_script("window.__setStatus('Saved links updated')");
                                        }
                                        Err(e) => {
                                            let msg = serde_json::to_string(&format!("Save failed: {e}"))
                                                .unwrap_or_else(|_| "\"Save failed\"".into());
                                            let _ = tabs[target].evaluate_script(
                                                &format!("window.__setSaveStatus && window.__setSaveStatus({msg}, false); \
                                                          window.__setSaveBanner && window.__setSaveBanner({msg}, false)"));
                                        }
                                    }
                                }
                                Err(_) => {
                                    let _ = tabs[target].evaluate_script(
                                        "window.__setSaveStatus && window.__setSaveStatus('Invalid saved links data', false)");
                                }
                            }
                        }
                        _ => {}
                    }
                }
                crate::ipc::UserEvent::FilesDropped { tab, paths } => {
                    if tab >= tabs.len() {
                        return;
                    }
                    let log_line = format!("{}\n", serde_json::json!({
                        "ts": std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis()).unwrap_or(0),
                        "action": "files_dropped",
                        "count": paths.len(),
                    }));
                    let _ = fs::OpenOptions::new().create(true).append(true)
                        .open(logs.join("actions.jsonl"))
                        .and_then(|mut f| std::io::Write::write_all(&mut f, log_line.as_bytes()));
                    let js = files_import_json(&paths);
                    // Always show the drawer so a silent drop is impossible.
                    if !files_open[tab] {
                        files_open[tab] = true;
                        let _ = tabs[tab].evaluate_script("window.__toggleFiles && window.__toggleFiles(true)");
                    }
                    let _ = tabs[tab].evaluate_script(&format!("window.__setFiles({js})"));
                }
                crate::ipc::UserEvent::PageLoaded { url, tab } => {
                    if tab == active { layout_cache.dirty = true; }
                    if tab < urls.len() {
                        // Closing a tab loads about:blank. A stale blank callback
                        // can arrive after the tab is reopened, so it must not
                        // replace the reopened tab's metadata or toolbar URL.
                        let is_blank_load = url == "about:blank";
                        if !closed.get(tab).copied().unwrap_or(false) && !is_blank_load {
                            urls[tab] = url.clone();
                            titles[tab] = if url == newtab_url {
                                "New Tab".into()
                            } else if url == settings_url {
                                "Settings".into()
                            } else {
                                Url::parse(&url).ok().and_then(|u| u.host_str().map(|h| h.to_string()))
                                    .unwrap_or_else(|| url.clone())
                            };
                            refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                        }
                        if tab == active && !is_blank_load {
                            if let Ok(js) = serde_json::to_string(&url) {
                                let _ = toolbar.evaluate_script(&format!("window.__setUrl({js})"));
                            }
                        }
                        // App pages render from saved links: New Tab chips and the
                        // Settings editor both read the same store on load.
                        if url == newtab_url || url == settings_url {
                            let links = crate::saved_links::load(&crate::saved_links::saved_links_path());
                            if let Ok(js) = serde_json::to_string(&links) {
                                let _ = tabs[tab].evaluate_script(&format!(
                                    "window.__setSavedLinks && window.__setSavedLinks({js})"));
                            }
                        }
                    }
                }
                crate::ipc::UserEvent::TabAction { kind, index } => match kind.as_str() {
                    "focus" => {
                        if let Some(i) = index.filter(|i| *i < tabs.len() && !closed[*i]) {
                            active = activate_tab(i, &tabs, &toolbar, &urls);
                            layout_cache.dirty = true;
                            refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                        }
                    }
                    "close" => {
                        if let Some(i) = index.filter(|i| *i < tabs.len() && !closed[*i]) {
                            closed[i] = true;
                            tabs[i].set_visible(false).ok();
                            tabs[i].load_url("about:blank").ok();
                            if closed.iter().all(|c| *c) {
                                // Never leave a blank page with a hidden active tab.
                                closed[i] = false;
                                tabs[i].load_url(newtab_url).ok();
                                urls[i] = newtab_url.to_string();
                                titles[i] = "New Tab".into();
                            }
                            if active == i || closed[active] {
                                if let Some(next) = closed.iter().position(|c| !c) {
                                    active = activate_tab(next, &tabs, &toolbar, &urls);
                                }
                            }
                            layout_cache.dirty = true;
                            refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                        }
                    }
                    "reopen" => {
                        if let Some(i) = index.filter(|i| *i < tabs.len() && closed[*i]) {
                            closed[i] = false;
                            let _ = tabs[i].load_url(newtab_url);
                            urls[i] = newtab_url.to_string();
                            titles[i] = "New Tab".into();
                            active = activate_tab(i, &tabs, &toolbar, &urls);
                            layout_cache.dirty = true;
                            refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                        }
                    }
                    "close_agent_tabs" => {
                        let targets = agent_close_indices(&closed, &agent_origin);
                        if !targets.is_empty() {
                            for &i in &targets {
                                closed[i] = true;
                                tabs[i].set_visible(false).ok();
                                tabs[i].load_url("about:blank").ok();
                            }
                            if closed[active] {
                                let preferred = closed
                                    .iter()
                                    .enumerate()
                                    .find(|(i, c)| !**c && !agent_origin.get(*i).copied().unwrap_or(false))
                                    .map(|(i, _)| i)
                                    .or_else(|| closed.iter().position(|c| !c));
                                if let Some(next) = preferred {
                                    active = activate_tab(next, &tabs, &toolbar, &urls);
                                }
                            }
                            layout_cache.dirty = true;
                            refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                        }
                    }
                    "newtab" => {
                        let next = if let Some(i) = closed.iter().position(|c| *c) {
                            tabs[i].load_url(newtab_url).ok();
                            urls[i] = newtab_url.to_string();
                            titles[i] = "New Tab".into();
                            closed[i] = false;
                            agent_origin[i] = false;
                            i
                        } else {
                            // Never overwrite an already-open tab.
                            match build_tab(
                                &mut context, &window, newtab_url, tabs.len(),
                                tab_proxy_template.clone(), tab_ipc_template.clone(),
                                &term_dir, &downloads, &logs,
                            ) {
                                Ok(tab) => {
                                    let i = tabs.len();
                                    let _ = tab.set_visible(true);
                                    tabs.push(tab);
                                    titles.push("New Tab".into());
                                    urls.push(newtab_url.to_string());
                                    closed.push(false);
                                    agent_origin.push(false);
                                    i
                                }
                                Err(e) => {
                                    eprintln!("agent-browser: could not create tab: {e}");
                                    return;
                                }
                            }
                        };
                        controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                            &terminal, &divider, &rail, &model_panel, &model_divider, model_size,
                            &toolbar, &tabs, &tab_strip, origin, scale));
                        active = activate_tab(next, &tabs, &toolbar, &urls);
                        layout_cache.dirty = true;
                        refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                    }
                    _ => {}
                },
                crate::ipc::UserEvent::VerifyClickSettle { text, fp_before, retry_point, reply, tab } => {
                    if tab != active {
                        let _ = reply.send(crate::protocol::Response::Text { text });
                        return;
                    }
                    // Settle re-fingerprint: retry via OS mouse only if the
                    // page still matches the pre-click fingerprint.
                    let slot = Arc::new(Mutex::new(Some(reply)));
                    let slot_cb = slot.clone();
                    let text_cb = text.clone();
                    let settle_js = fingerprint_js();
                    if tabs[tab]
                        .evaluate_script_with_callback(&settle_js, move |fp_now| {
                            let fp_now_str = match script_json_value(&fp_now) {
                                Some(serde_json::Value::String(s)) => s,
                                Some(other) => other.to_string(),
                                None => String::new(),
                            };
                            let settled_unchanged =
                                !fp_now_str.is_empty() && fp_now_str == fp_before;
                            let via_os =
                                settled_unchanged && os_mouse_click_at(retry_point.0, retry_point.1);
                            if let Some(reply) = slot_cb.lock().unwrap().take() {
                                let text = if via_os {
                                    match script_json_value(&text_cb) {
                                        Some(mut v) => {
                                            if let Some(obj) = v.as_object_mut() {
                                                obj.insert(
                                                    "via".into(),
                                                    serde_json::Value::String("os-mouse".into()),
                                                );
                                            }
                                            v.to_string()
                                        }
                                        None => text_cb.clone(),
                                    }
                                } else {
                                    text_cb.clone()
                                };
                                let _ = reply.send(crate::protocol::Response::Text { text });
                            }
                        })
                        .is_err()
                    {
                        if let Some(reply) = slot.lock().unwrap().take() {
                            let _ = reply.send(crate::protocol::Response::Text { text });
                        }
                    }
                }
                crate::ipc::UserEvent::PageQueryResult { kind, text, reply, tab } => {
                    if tab != active {
                        let _ = reply.send(crate::protocol::Response::Error {
                            message: "tab changed during page query".into(),
                        });
                        return;
                    }
                    if kind == "verify_text" {
                        let message = if script_ok(&text) {
                            "typed".to_string()
                        } else {
                            "typed text not found in focused element (focus_not_acquired)".to_string()
                        };
                        let response = if script_ok(&text) {
                            crate::protocol::Response::Ok { message }
                        } else {
                            crate::protocol::Response::Error { message }
                        };
                        let _ = reply.send(response);
                        return;
                    }
                    let is_scan = kind == "page_elements" || kind == "layout" || kind == "page_text";
                    let converted = if is_scan {
                        match serde_json::from_str::<serde_json::Value>(&text) {
                            Ok(raw) => {
                                let mut v = match raw {
                                    serde_json::Value::String(s) => {
                                        serde_json::from_str::<serde_json::Value>(&s)
                                            .unwrap_or(serde_json::Value::Null)
                                    }
                                    other => other,
                                };
                                let inner_w = v.get("innerWidth").and_then(|x| x.as_f64()).unwrap_or(1.0);
                                let inner_h = v.get("innerHeight").and_then(|x| x.as_f64()).unwrap_or(1.0);
                                let vv = controller.viewport();
                                let rx = vv.width as f64 / inner_w.max(1.0);
                                let ry = vv.height as f64 / inner_h.max(1.0);
                                if let Some(elements) = v.get_mut("elements").and_then(|e| e.as_array_mut()) {
                                    for el in elements.iter_mut() {
                                        if let (Some(x), Some(y)) = (
                                            el.get("x").and_then(|n| n.as_f64()),
                                            el.get("y").and_then(|n| n.as_f64()),
                                        ) {
                                            let screen_x = (vv.x as f64 + x * rx) as i32;
                                            let screen_y = (vv.y as f64 + y * ry) as i32;
                                            el["sx"] = serde_json::json!(screen_x);
                                            el["sy"] = serde_json::json!(screen_y);
                                            // Explicit names remove the ambiguity that
                                            // made screenshot page coords look clickable.
                                            el["screen_x"] = serde_json::json!(screen_x);
                                            el["screen_y"] = serde_json::json!(screen_y);
                                            el["page_x"] = serde_json::json!(x as i32);
                                            el["page_y"] = serde_json::json!(y as i32);
                                            if let (Some(w), Some(h)) = (
                                                el.get("w").and_then(|n| n.as_f64()),
                                                el.get("h").and_then(|n| n.as_f64()),
                                            ) {
                                                let (screen_w, screen_h) = screen_dimensions(w, h, rx, ry);
                                                el["screen_w"] = serde_json::json!(screen_w);
                                                el["screen_h"] = serde_json::json!(screen_h);
                                            }
                                        }
                                    }
                                }
                                v
                            }
                            Err(_) => {
                                let _ = reply.send(crate::protocol::Response::Error {
                                    message: "invalid layout scan result".into(),
                                });
                                return;
                            }
                        }
                    } else {
                        serde_json::Value::String(text)
                    };
                    // WebView2 serializes the JS string result; unwrap once.
                    let mut converted = match converted {
                        serde_json::Value::String(s) => {
                            serde_json::from_str::<serde_json::Value>(&s)
                                .unwrap_or(serde_json::Value::Null)
                        }
                        other => other,
                    };

                    if kind == "layout" {
                        let mut entries = Vec::new();
                        if let Some(elements) = converted.get("elements").and_then(|e| e.as_array()) {
                            for (n, el) in elements.iter().enumerate() {
                                entries.push(LayoutEntry {
                                    id: el.get("id").and_then(|v| v.as_str())
                                        .map(str::to_string).unwrap_or_else(|| format!("e{}", n + 1)),
                                    tag: el.get("tag").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                    role: el.get("role").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                    input_type: el.get("input_type").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                    label: el.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                    sx: el.get("sx").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                                    sy: el.get("sy").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                                    screen_x: el.get("screen_x").and_then(|v| v.as_i64())
                                        .unwrap_or_else(|| el.get("sx").and_then(|v| v.as_i64()).unwrap_or(0)) as i32,
                                    screen_y: el.get("screen_y").and_then(|v| v.as_i64())
                                        .unwrap_or_else(|| el.get("sy").and_then(|v| v.as_i64()).unwrap_or(0)) as i32,
                                    page_x: el.get("page_x").and_then(|v| v.as_i64())
                                        .unwrap_or_else(|| el.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as i64) as i32,
                                    page_y: el.get("page_y").and_then(|v| v.as_i64())
                                        .unwrap_or_else(|| el.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as i64) as i32,
                                    w: el.get("w").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                                    h: el.get("h").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                                });
                            }
                        }
                        layout_cache = LayoutCache {
                            tab,
                            url: urls[tab].clone(),
                            entries,
                            dirty: false,
                        };
                        let _ = reply.send(crate::protocol::Response::Text {
                            text: layout_json(&layout_cache),
                        });
                        return;
                    }

                    if kind == "page_text" {
                        if let Some(snapshot) = converted.as_object_mut() {
                            snapshot.insert("active_tab".into(), serde_json::json!(active));
                            snapshot.insert(
                                "tabs".into(),
                                serde_json::json!(tab_snapshot(&titles, &urls, &closed, active)),
                            );
                            snapshot.insert("safe_control_labels".into(), serde_json::json!(true));
                        }
                    }

                    // page_text and scroll_into_view both return a JSON object
                    // string from JS; after unwrapping once `converted` is that
                    // object. Indexing [0] used to yield an empty string.
                    let output = converted.to_string();
                    let _ = reply.send(crate::protocol::Response::Text { text: output });
                }
                crate::ipc::UserEvent::ModelAction { kind, value } => match kind.as_str() {
                    "model_ready" => {
                        push_model_status(&model_panel, &local_model);
                    }
                    "model_toggle" => {
                        model_size = if model_size > 0 { 0 } else { 220 };
                        let _ = terminal.evaluate_script(&format!(
                            "window.__setModelVisible && window.__setModelVisible({})",
                            model_size > 0
                        ));
                        controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                            &terminal, &divider, &rail, &model_panel, &model_divider, model_size,
                            &toolbar, &tabs, &tab_strip, origin, scale));
                        push_model_status(&model_panel, &local_model);
                    }
                    "model_split" => {
                        if let Some(delta) = value.and_then(|v| v.parse::<i32>().ok()) {
                            let signed = if dock == "left" { delta } else { -delta };
                            model_size = (model_size + signed).clamp(120, 600);
                            controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                                &terminal, &divider, &rail, &model_panel, &model_divider, model_size,
                                &toolbar, &tabs, &tab_strip, origin, scale));
                        }
                    }
                    "model_load" => {
                        if let Some(path) = value {
                            let model = local_model.clone();
                            let proxy = ui_proxy.clone();
                            std::thread::spawn(move || {
                                let result = model.load(&path);
                                let _ = proxy.send_event(crate::ipc::UserEvent::ModelLoaded {
                                    result, reply: None,
                                });
                            });
                        }
                    }
                    "model_use" => {
                        if let Some(provider) = value {
                            let _ = local_model.use_provider(&provider);
                            push_model_status(&model_panel, &local_model);
                        }
                    }
                    "model_stop" => {
                        let _ = local_model.stop();
                        push_model_status(&model_panel, &local_model);
                    }
                    _ => {}
                },
                crate::ipc::UserEvent::ModelLoaded { result, reply } => {
                    let ok = result.is_ok();
                    controller.log_command(
                        &crate::protocol::Command::ModelLoad { path: String::new() }, ok,
                    );
                    push_model_status(&model_panel, &local_model);
                    if let Some(reply) = reply {
                        let _ = reply.send(match result {
                            Ok(msg) => crate::protocol::Response::Ok { message: msg },
                            Err(msg) => crate::protocol::Response::Error { message: msg },
                        });
                    } else if !ok {
                        eprintln!("agent-browser: UI model load failed");
                    }
                }
                crate::ipc::UserEvent::WindowAction { action } => {
                    if action == "close" {
                        stop_observer(&observer_child);
                        for tab in &terminal_tabs {
                            tab.session.terminate();
                        }
                        *control_flow = ControlFlow::Exit;
                    } else {
                        window_command(&action);
                    }
                }
                crate::ipc::UserEvent::LayoutDirty => { layout_cache.dirty = true; }
                crate::ipc::UserEvent::UpdateCheck => {
                    let p = ui_proxy.clone();
                    let _ = terminal.evaluate_script("window.__setUpdateStatus('Checking…')");
                    std::thread::spawn(move || {
                        let result = crate::updater::check_latest();
                        let _ = p.send_event(crate::ipc::UserEvent::UpdateChecked { result });
                    });
                }
                crate::ipc::UserEvent::UpdateChecked { result } => {
                    let show = |payload: serde_json::Value| {
                        if let Ok(js) = serde_json::to_string(&payload) {
                            let _ = terminal.evaluate_script(
                                &format!("window.__showUpdateDialog && window.__showUpdateDialog({js})"));
                        }
                    };
                    match result {
                        Err(msg) => {
                            let short: String = msg.chars().take(100).collect();
                            if let Ok(js) = serde_json::to_string(&format!("Check failed: {short}")) {
                                let _ = terminal.evaluate_script(
                                    &format!("window.__setUpdateStatus({js})"));
                            }
                            show(serde_json::json!({
                                "title": "Could not check for updates",
                                "message": msg,
                                "actions": [{ "label": "Close", "action": "close" }],
                            }));
                        }
                        Ok(None) => {
                            let _ = terminal.evaluate_script("window.__setUpdateStatus('Up to date')");
                            show(serde_json::json!({
                                "title": "You are up to date",
                                "message": "You are running the latest Agent Browser version.",
                                "actions": [{ "label": "Close", "action": "close", "primary": true }],
                            }));
                        }
                        Ok(Some(info)) => {
                            if let Ok(js) = serde_json::to_string(&format!("Update {} available", info.version)) {
                                let _ = terminal.evaluate_script(&format!("window.__setUpdateStatus({js})"));
                            }
                            if crate::updater::is_skipped(&root, &info.tag) {
                                show(serde_json::json!({
                                    "title": "Update skipped",
                                    "message": format!("Update {} is available but was skipped. You can check again any time.", info.version),
                                    "actions": [{ "label": "Close", "action": "close", "primary": true }],
                                }));
                                return;
                            }
                            pending_update = Some(info.clone());
                            let notes: String = info.notes.chars().take(600).collect();
                            show(serde_json::json!({
                                "title": format!("Agent Browser {} is available", info.version),
                                "version": info.version,
                                "notes": notes,
                                "actions": [
                                    { "label": "Download update", "action": "install", "primary": true },
                                    { "label": "Remind me later", "action": "later" },
                                    { "label": "Skip this version", "action": "skip" },
                                ],
                            }));
                        }
                    }
                }
                crate::ipc::UserEvent::UpdateChoice { choice } => {
                    match choice.as_str() {
                        "install" => {
                            if let Some(release) = pending_update.take() {
                                let p = ui_proxy.clone();
                                let app_root = root.clone();
                                let _ = terminal.evaluate_script(
                                    "window.__setUpdateStatus('Downloading update…')");
                                // Stage-only: download + verify into pending and
                                // let the launcher install on the next start.
                                // Never exit or terminate this session here.
                                std::thread::spawn(move || {
                                    match crate::updater::stage_pending(&app_root, &release) {
                                        Ok(_) => {
                                            let _ = p.send_event(
                                                crate::ipc::UserEvent::UpdateStaged {
                                                    version: release.version.clone(),
                                                },
                                            );
                                        }
                                        Err(e) => {
                                            let _ = p.send_event(
                                                crate::ipc::UserEvent::UpdateFailed { message: e },
                                            );
                                        }
                                    }
                                });
                            }
                        }
                        "later" => {
                            pending_update = None;
                            let _ = terminal.evaluate_script("window.__setUpdateStatus('Update available')");
                        }
                        "close" => {
                            pending_update = None;
                        }
                        "skip" => {
                            if let Some(release) = pending_update.take() {
                                crate::updater::skip(&root, &release.tag);
                            }
                            let _ = terminal.evaluate_script("window.__setUpdateStatus('Update skipped')");
                        }
                        _ => {}
                    }
                }
                crate::ipc::UserEvent::UpdateStaged { version } => {
                    let _ = terminal.evaluate_script(
                        "window.__setUpdateStatus && window.__setUpdateStatus('Update staged for next start')");
                    let show = |payload: serde_json::Value| {
                        if let Ok(js) = serde_json::to_string(&payload) {
                            let _ = terminal.evaluate_script(
                                &format!("window.__showUpdateDialog && window.__showUpdateDialog({js})"));
                        }
                    };
                    show(serde_json::json!({
                        "title": "Update downloaded",
                        "message": format!("Version {version} is staged and will install the next time Agent Browser starts. This session stays untouched — no restart needed now."),
                        "actions": [{ "label": "Close", "action": "close", "primary": true }],
                    }));
                }
                crate::ipc::UserEvent::UpdateFailed { message } => {
                    let show = |payload: serde_json::Value| {
                        if let Ok(js) = serde_json::to_string(&payload) {
                            let _ = terminal.evaluate_script(
                                &format!("window.__showUpdateDialog && window.__showUpdateDialog({js})"));
                        }
                    };
                    show(serde_json::json!({
                        "title": "Update failed",
                        "message": message,
                        "actions": [{ "label": "Close", "action": "close", "primary": true }],
                    }));
                }
                crate::ipc::UserEvent::TabsReady => {
                    refresh_tabs(&tab_strip, &titles, &urls, active, &closed, &agent_origin);
                }
                crate::ipc::UserEvent::SetDock { mode } => {
                    dock = if mode == "toggle" {
                        if dock == "left" { "bottom".into() } else { "left".into() }
                    } else { mode };
                    term_size = if dock == "left" { TERMINAL_W } else { win_h / 2 };
                    layout_cache.dirty = true;
                    let _ = terminal.evaluate_script(&format!("window.__setDock('{dock}')"));
                    let _ = divider.evaluate_script(&format!("window.__setDock('{dock}')"));
                    let _ = model_divider.evaluate_script(
                        &format!("window.__setModelDivider && window.__setModelDivider('{dock}')"),
                    );
                    controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                        &terminal, &divider, &rail, &model_panel, &model_divider, model_size, &toolbar, &tabs, &tab_strip, origin, scale));
                    let _ = terminal.evaluate_script("window.__fit && window.__fit()");
                }
                crate::ipc::UserEvent::SplitDelta { delta } => {
                    let (min_size, max_size) = if dock == "left" {
                        (MIN_TERM, (win_w * 32 / 100).max(MIN_TERM).min(win_w - 360))
                    } else {
                        (180, (win_h * 40 / 100).max(180).min(win_h - 300))
                    };
                    // In bottom dock, dragging the divider down shrinks the
                    // bottom terminal; in left dock it grows the left panel.
                    let signed = if dock == "left" { delta } else { -delta };
                    term_size = (term_size + signed).clamp(min_size, max_size);
                    layout_cache.dirty = true;
                    controller.set_viewport(layout_bounds(&dock, term_size, terminal_hidden, win_w, win_h,
                        &terminal, &divider, &rail, &model_panel, &model_divider, model_size, &toolbar, &tabs, &tab_strip, origin, scale));
                    let _ = terminal.evaluate_script("window.__fit && window.__fit()");
                }
            },
            _ => {}
        }
        let _ = (&terminal, &divider, &rail, &model_panel, &model_divider, &toolbar, &tabs, &tab_strip, &terminal_tabs, &context);
    });
}

#[cfg(test)]
mod tests {
    use super::{
        append_bounded_buffer, apply_app_identity, decode_base64, decode_icon_rgba,
        files_import_json, navigation_url, safe_image_filename, save_image_js,
        set_visual_observer_interpreter, terminal_tab_entries, terminal_view_calls,
        valid_update_choice, write_global_mcp, MAX_TERM_BUFFER,
    };

    /// The process must claim an explicit identity, otherwise Windows groups
    /// the window under the launcher process and shows a generic taskbar icon.
    #[test]
    fn the_process_claims_an_explicit_app_user_model_id() {
        #[cfg(target_os = "windows")]
        {
            let identity = apply_app_identity()
                .expect("the process should be able to set an explicit AppUserModelID");
            assert_eq!(
                identity, "Shuash11.AgentBrowser",
                "the process claimed the wrong identity"
            );
        }
    }

    /// The real icon must decode, or the app silently falls back to the
    /// system default and the taskbar shows a generic icon again.
    #[test]
    fn the_bundled_app_icon_decodes_to_rgba() {
        let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("app.ico");
        assert!(icon.is_file(), "assets/app.ico is missing at {}", icon.display());

        let (rgba, w, h) = decode_icon_rgba(&icon)
            .unwrap_or_else(|| panic!("assets/app.ico did not decode at {}", icon.display()));

        assert!(w > 0 && h > 0, "the icon decoded to {w}x{h}");
        assert_eq!(
            rgba.len(),
            (w as usize) * (h as usize) * 4,
            "the RGBA buffer does not match the reported dimensions"
        );
        assert!(
            rgba.chunks(4).any(|px| px[3] != 0),
            "the icon decoded to a fully transparent image"
        );
    }

    /// Build a fake install tree and return it plus the global config path.
    fn fake_install(tag: &str, with_python: bool) -> (std::path::PathBuf, std::path::PathBuf) {
        let base = std::env::temp_dir().join(format!("agent-browser-global-mcp-{tag}"));
        let _ = std::fs::remove_dir_all(&base);
        let exe_dir = base.join("target").join("release");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::write(exe_dir.join("agent-browser.exe"), b"stub").unwrap();
        let observer_dir = base.join("visual-observer");
        std::fs::create_dir_all(&observer_dir).unwrap();
        std::fs::write(observer_dir.join("mcp_server.py"), b"# stub").unwrap();
        if with_python {
            let python_dir = base.join("runtime").join("python");
            std::fs::create_dir_all(&python_dir).unwrap();
            std::fs::write(python_dir.join("python.exe"), b"stub").unwrap();
        }
        let config = base.join("opencode.json");
        (base, config)
    }

    #[test]
    fn the_global_config_uses_the_bundled_interpreter() {
        let (base, config) = fake_install("bundled", true);
        write_global_mcp(&config, &base);

        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let servers = &parsed["mcp"]["servers"];
        let observer = servers["visual-observer"]["command"][0]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            observer.ends_with("python.exe"),
            "the observer should run on the bundled interpreter, got {observer}"
        );
        assert!(
            observer.starts_with(&base.to_string_lossy().to_string()),
            "the interpreter should live inside the install folder, got {observer}"
        );

        /* The browser server still points at the app itself. */
        let browser = servers["agent-browser"]["command"][0].as_str().unwrap();
        assert!(browser.ends_with("target/release/agent-browser.exe"), "{browser}");

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn the_global_config_falls_back_to_the_system_python() {
        let (base, config) = fake_install("system", false);
        write_global_mcp(&config, &base);

        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(parsed["mcp"]["servers"]["visual-observer"]["command"][0], "python");

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn the_global_config_keeps_the_users_own_settings() {
        let (base, config) = fake_install("preserve", true);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            r#"{"theme":"dark","mcp":{"servers":{"my-tools":{"command":["node","x.js"]}}}}"#,
        )
        .unwrap();

        write_global_mcp(&config, &base);

        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert!(parsed["mcp"]["servers"]["my-tools"].is_object());

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn the_observer_server_uses_the_bundled_interpreter() {
        let config = r#"{
  "mcp": {
    "servers": {
      "agent-browser": {
        "type": "local",
        "command": [
          "./target/release/agent-browser.exe",
          "mcp"
        ]
      },
      "visual-observer": {
        "type": "local",
        "command": [
          "python",
          "./visual-observer/mcp_server.py"
        ]
      }
    }
  }
}"#;
        let updated =
            set_visual_observer_interpreter(config, "C:/app/runtime/python/python.exe");
        assert!(updated.contains(r#""C:/app/runtime/python/python.exe""#));
        assert!(!updated.contains(r#""python","#));
        /* The agent-browser server must keep its own command. */
        assert!(updated.contains(r#""./target/release/agent-browser.exe""#));
        /* Only the observer's interpreter changes. */
        assert_eq!(updated.matches("python.exe").count(), 1);
    }

    #[test]
    fn a_windows_interpreter_path_stays_valid_json() {
        let config = r#"{"mcp":{"servers":{"visual-observer":{"command":["python","x.py"]}}}}"#;
        let updated =
            set_visual_observer_interpreter(config, r"C:\Program Files\Agent Browser\runtime\python\python.exe");
        /* Backslashes are escaped, so the file still parses as JSON. */
        assert!(updated.contains(r#""C:\\Program Files\\Agent Browser\\runtime\\python\\python.exe""#));
        let parsed: serde_json::Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(
            parsed["mcp"]["servers"]["visual-observer"]["command"][0],
            r"C:\Program Files\Agent Browser\runtime\python\python.exe"
        );
    }

    #[test]
    fn a_config_without_the_observer_server_is_left_alone() {
        let config = r#"{"mcp":{"servers":{"agent-browser":{"command":["python"]}}}}"#;
        assert_eq!(
            set_visual_observer_interpreter(config, "C:/python.exe"),
            config
        );
    }

    #[test]
    fn terminal_view_restores_focus_after_the_tab_strip_is_rebuilt() {
        let calls = terminal_view_calls("[]", "");
        /* Rebuilding the strip drops DOM focus; the last call must give the
           keyboard back to the terminal, otherwise typing goes nowhere. */
        assert_eq!(calls.first().map(String::as_str), Some("window.__termClear && window.__termClear()"));
        assert!(calls.iter().any(|c| c.starts_with("window.__setTerminalTabs(")));
        assert_eq!(calls.last().map(String::as_str), Some("window.__termFocus && window.__termFocus()"));
        assert!(calls.iter().any(|c| c.contains("window.__fit")));
    }

    #[test]
    fn terminal_view_replays_the_selected_terminal_scrollback() {
        let calls = terminal_view_calls("[]", "hello\r\n$ ");
        let write = calls.iter().find(|c| c.starts_with("window.__termWrite(")).unwrap();
        assert_eq!(write, "window.__termWrite(\"hello\\r\\n$ \")");
    }

    #[test]
    fn terminal_tab_entries_are_indexed_and_mark_active() {
        let titles = vec!["Terminal 1".to_string(), "Terminal 2".to_string()];
        let value: serde_json::Value =
            serde_json::from_str(&terminal_tab_entries(&titles, 1)).unwrap();
        let entries = value.as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["title"], "Terminal 1");
        assert_eq!(entries[0]["active"], false);
        assert_eq!(entries[1]["title"], "Terminal 2");
        assert_eq!(entries[1]["active"], true);
        assert_eq!(entries[0]["closable"], true);
    }

    #[test]
    fn terminal_output_buffers_are_bounded() {
        let mut buffer = String::new();
        append_bounded_buffer(&mut buffer, &"x".repeat(MAX_TERM_BUFFER + 50));
        assert_eq!(buffer.len(), MAX_TERM_BUFFER);
        append_bounded_buffer(&mut buffer, "tail");
        assert!(buffer.ends_with("tail"));
        assert_eq!(buffer.len(), MAX_TERM_BUFFER);
    }

    #[test]
    fn terminal_output_buffers_truncate_on_char_boundaries() {
        let mut buffer = "é".repeat(MAX_TERM_BUFFER / 2);
        append_bounded_buffer(&mut buffer, &"é".repeat(MAX_TERM_BUFFER));
        assert!(buffer.is_char_boundary(buffer.len()));
        assert!(buffer.len() <= MAX_TERM_BUFFER);
        assert!(buffer.chars().all(|c| c == 'é'));
    }

    #[test]
    fn terminal_ui_markup_includes_tabs_rail_and_clear_hook() {
        let html = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/terminal/index.html"),
        ).unwrap();
        assert!(html.contains("id=\"termTabs\""));
        assert!(html.contains("window.__setTerminalTabs"));
        assert!(html.contains("terminal_new"));
        assert!(html.contains("terminal_hide"));
        assert!(html.contains("window.__termClear"));
        assert!(html.contains("window.__termFocus"));

        let rail = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/terminal/rail.html"),
        ).unwrap();
        assert!(rail.contains("terminal_show"));
    }

    #[test]
    fn base64_decodes_png_header() {
        // 1x1 transparent PNG, base64 payload after the data-URL comma.
        let data = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let bytes = decode_base64(data).unwrap();
        assert_eq!(&bytes[..4], &[0x89, b'P', b'N', b'G']);
    }

    #[test]
    fn download_filenames_cannot_escape_downloads_folder() {
        assert_eq!(safe_image_filename("../../secret.png"), "secret.png");
        assert_eq!(safe_image_filename("C:\\Windows\\evil.png"), "evil.png");
        assert_eq!(safe_image_filename(".."), "image.png");
        assert_eq!(safe_image_filename(""), "image.png");
        assert_eq!(safe_image_filename("my photo?v=2.png"), "my_photo_v_2.png");
    }

    #[test]
    fn update_dialog_choices_are_restricted() {
        assert!(valid_update_choice("install"));
        assert!(valid_update_choice("later"));
        assert!(valid_update_choice("skip"));
        assert!(valid_update_choice("close"));
        assert!(!valid_update_choice("javascript:alert(1)"));
        assert!(!valid_update_choice(""));
    }

    #[test]
    fn update_dialog_markup_uses_theme_tokens() {
        let html = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/terminal/index.html"),
        ).unwrap();
        assert!(html.contains("id=\"updateOverlay\""));
        assert!(html.contains("role=\"dialog\""));
        assert!(html.contains("var(--surface-solid)"));
        assert!(html.contains("window.__showUpdateDialog"));
        assert!(html.contains("update_action"));
        assert!(html.contains("prefers-reduced-motion"));
    }

    #[test]
    fn image_export_js_uses_canvas_and_returns_base64() {
        let js = save_image_js(0, "image.png");
        assert!(js.contains("getContext('2d').drawImage"));
        assert!(js.contains("toDataURL('image/png')"));
        assert!(js.contains("image_not_loaded"));
        assert!(js.contains("imgs[0]"));
    }

    #[test]
    fn bare_host_gets_https() {
        assert_eq!(navigation_url("example.com"), Some("https://example.com/".into()));
        assert_eq!(navigation_url("localhost:8080"), Some("https://localhost:8080/".into()));
    }

    #[test]
    fn opaque_schemes_are_preserved() {
        assert_eq!(navigation_url("about:blank"), Some("about:blank".into()));
        assert_eq!(navigation_url("myapp:open"), Some("myapp:open".into()));
        assert_eq!(navigation_url("https://example.com"), Some("https://example.com/".into()));
    }

    #[test]
    fn empty_destination_is_rejected() {
        assert_eq!(navigation_url("  "), None);
    }

    #[test]
    fn dropped_files_are_imported_into_shared_folder() {
        let base = std::env::temp_dir().join("ab-dropped-test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let src = base.join("a.txt");
        std::fs::write(&src, "hello").unwrap();
        std::env::set_var("AGENT_BROWSER_SHARED_DIR", base.join("shared"));
        let json = files_import_json(&[src]);
        std::env::remove_var("AGENT_BROWSER_SHARED_DIR");
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["status"], "Added 1 file(s)");
        assert!(base.join("shared").join("a.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn image_files_get_data_url_preview_and_text_files_stay_text() {
        let base = std::env::temp_dir().join("ab-image-preview-test");
        let _ = std::fs::remove_dir_all(&base);
        let shared = base.join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("x.png"), [137u8, 80, 78, 71]).unwrap();
        std::fs::write(shared.join("a.txt"), "hello").unwrap();
        std::env::set_var("AGENT_BROWSER_SHARED_DIR", &shared);
        let img = super::files_read_json("x.png");
        let txt = super::files_read_json("a.txt");
        std::env::remove_var("AGENT_BROWSER_SHARED_DIR");
        let img: serde_json::Value = serde_json::from_str(&img).unwrap();
        assert!(img.get("error").is_none(), "image preview errored: {img}");
        let data = img["image_data"].as_str().expect("image_data present");
        assert!(data.starts_with("data:image/png;base64,"), "unexpected prefix: {data}");
        assert_eq!(img["file_url"].as_str().unwrap().ends_with("x.png"), true);
        let txt: serde_json::Value = serde_json::from_str(&txt).unwrap();
        assert_eq!(txt["text"], "hello");
        assert!(txt.get("image_data").is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dropped_image_data_url_roundtrips_bytes() {
        assert_eq!(super::b64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(super::b64_decode("iVBORw0KGgo="), Some(vec![137u8, 80, 78, 71, 13, 10, 26, 10]));
        assert!(super::b64_decode("%%%invalid%%%").is_none());
        let base = std::env::temp_dir().join("ab-drop-image-test");
        let _ = std::fs::remove_dir_all(&base);
        let shared = base.join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        std::env::set_var("AGENT_BROWSER_SHARED_DIR", &shared);
        let json = super::files_save_json(
            "{\"name\":\"x.png\",\"data_url\":\"data:image/png;base64,iVBORw0KGgo=\"}",
        );
        std::env::remove_var("AGENT_BROWSER_SHARED_DIR");
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(parsed.get("error").is_none(), "image save errored: {parsed}");
        assert_eq!(std::fs::read(shared.join("x.png")).unwrap(), vec![137u8, 80, 78, 71, 13, 10, 26, 10]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn agent_close_indices_never_closes_last_open_tab() {
        // Mixed: only open agent tabs, user tabs kept.
        assert_eq!(
            super::agent_close_indices(&[false, false, true, false], &[false, true, true, false]),
            vec![1]
        );
        // All open tabs are agent tabs: keep the first one open.
        assert_eq!(
            super::agent_close_indices(&[false, false, false], &[true, true, true]),
            vec![1, 2]
        );
        // No agent tabs.
        assert!(super::agent_close_indices(&[false, false], &[false, false]).is_empty());
        // Short origin vec: missing entries count as user tabs, so the one
        // recorded agent tab still closes (a user tab remains open).
        assert_eq!(
            super::agent_close_indices(&[false, false], &[true]),
            vec![0]
        );
    }

    #[test]
    fn dom_fill_handles_contenteditable_and_inputs() {
        let by_id = super::dom_fill_js(Some(2), "", "hello");
        assert!(by_id.contains("execCommand('insertText'"));
        assert!(by_id.contains("InputEvent"));
        assert!(by_id.contains("scrollIntoView"));
        // ID-fill must enumerate the same filtered set as the layout cache
        // (index-space contract) and refuse non-textbox picks explicitly.
        assert!(by_id.contains(super::FILTERED_SET_JS));
        assert!(by_id.contains("not_a_textbox"));
        assert!(by_id.contains("password_field"));
        assert!(by_id.contains("isTb"));
        // Readback must tolerate editor whitespace differences and fall back
        // to innerText for virtualized editors (no false "type failed").
        assert!(by_id.contains("norm(back).indexOf(norm(text))"));
        assert!(by_id.contains("innerText"));
        let by_target = super::dom_fill_js(None, "Message", "hi");
        assert!(by_target.contains("Message"));
        assert!(by_target.contains("HTMLTextAreaElement.prototype"));
    }

    #[test]
    fn dom_click_sets_focus_for_contenteditable() {
        let js = super::dom_click_js(0);
        assert!(js.contains("isContentEditable"));
        assert!(js.contains("sel.addRange"));
        assert!(js.contains("focused"));
    }

    #[test]
    fn verify_type_reads_focused_value() {
        let js = super::verify_type_js("hello");
        assert!(js.contains("activeElement"));
        assert!(js.contains("textContent"));
        assert!(js.contains("hello"));
    }

    #[test]
    fn layout_entries_expose_explicit_coordinate_spaces() {
        let entry = super::LayoutEntry {
            id: "e1".into(), tag: "DIV".into(), role: "textbox".into(),
            input_type: String::new(),
            label: "Prompt".into(), sx: 100, sy: 200, screen_x: 100,
            screen_y: 200, page_x: 50, page_y: 60, w: 30, h: 20,
        };
        let json = serde_json::to_value(&entry).unwrap();
        assert_eq!(json["sx"], 100);
        assert_eq!(json["screen_x"], 100);
        assert_eq!(json["page_x"], 50);
    }

    #[test]
    fn tab_snapshot_contains_only_open_tabs_and_marks_active_index() {
        let rows = super::tab_snapshot(
            &["One".into(), "Closed".into(), "Three".into()],
            &["https://one.test".into(), "about:blank".into(), "https://three.test".into()],
            &[false, true, false],
            2,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].index, 0);
        assert!(!rows[0].active);
        assert_eq!(rows[1].index, 2);
        assert!(rows[1].active);
    }

    #[test]
    fn dom_control_labels_never_read_field_values() {
        let controls = super::page_elements_js();
        let scroll = super::scroll_into_view_js("Continue");
        assert!(!controls.contains(".value"));
        assert!(!scroll.contains(".value"));
        assert!(controls.contains("[password field]"));
        assert!(controls.contains("aria-label"));
        assert!(controls.contains("!editable"));
        assert!(scroll.contains("type==='password'"));
    }

    #[test]
    fn page_text_uses_safe_controls_and_includes_visible_draft_text() {
        let js = super::page_text_js();
        assert!(js.contains("scan.elements"));
        assert!(js.contains("TEXTAREA:1"));
        assert!(js.contains("SELECT:1"));
        assert!(js.contains("OPTION:1"));
        assert!(js.contains("walk(root)"));
        assert!(js.contains("textTruncated"));
        assert!(js.contains("slice(0,200000)"));
        assert!(js.contains("controls_truncated"));
        assert!(js.contains("slice(0,500)"));
        assert!(!js.contains("document.body&&document.body.innerText"));
        assert!(!js.contains(".value"));
    }

    #[test]
    fn dom_control_dimensions_are_scaled_to_physical_pixels() {
        assert_eq!(super::screen_dimensions(100.0, 40.0, 1.5, 1.25), (150, 50));
    }

    #[test]
    fn observer_script_resolves_bundled_and_development_layouts() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "ab-observer-path-{}-{nonce}",
            std::process::id()
        ));
        let tools = base.join("tools");
        let app = tools.join("agent-browser");
        let sibling_observer = tools.join("visual-observer").join("mcp_server.py");
        let bundled_observer = app.join("visual-observer").join("mcp_server.py");
        std::fs::create_dir_all(sibling_observer.parent().unwrap()).unwrap();
        std::fs::create_dir_all(bundled_observer.parent().unwrap()).unwrap();
        std::fs::write(&sibling_observer, "").unwrap();
        std::fs::write(&bundled_observer, "").unwrap();

        std::fs::write(app.join("Cargo.toml"), "").unwrap();
        assert_eq!(super::visual_observer_script(&app), sibling_observer);
        std::fs::remove_file(app.join("Cargo.toml")).unwrap();
        assert_eq!(super::visual_observer_script(&app), bundled_observer);
        std::fs::remove_file(&bundled_observer).unwrap();
        assert_eq!(super::visual_observer_script(&app), sibling_observer);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn script_results_are_parsed_defensively() {
        assert!(super::script_ok("true"));
        assert!(super::script_ok("{\"ok\":true,\"focused\":true}"));
        assert!(super::script_ok("\"{\\\"ok\\\":true}\""));
        assert!(!super::script_ok("false"));
        assert!(!super::script_ok("{\"ok\":false}"));
        assert!(!super::script_ok("not json"));
    }

    #[test]
    fn verify_click_reports_target_kind_and_fingerprint() {
        let js = super::dom_click_verify_js(Some(1), 0, 0);
        assert!(js.contains("kindOf"));
        assert!(js.contains("fp_before"));
        assert!(js.contains("'submit'"));
        assert!(js.contains("'link'"));
        // Fingerprint-only probe for the settle re-check: same fingerprint
        // function, invoked, with no click.
        let fp = super::fingerprint_js();
        assert!(fp.contains("location.href"));
        assert!(!fp.contains(".click()"));
        // Result parsing used by the fallback eligibility check.
        let v = super::script_json_value("{\"ok\":true,\"changed\":false,\"kind\":\"other\"}")
            .unwrap();
        assert_eq!(v["kind"], "other");
        assert_eq!(v["changed"], false);
    }
}
