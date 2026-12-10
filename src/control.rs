//! GUI-side action executor. Enforces viewport scoping and credential safety.

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use screenshots::Screen;
use wry::WebView;

use crate::protocol::{action_point, Command, MouseButton, Response, Viewport};

#[cfg(test)]
mod tests {
    use super::key_produces_text;

    #[test]
    fn text_producing_keys_are_detected() {
        assert!(key_produces_text("a"));
        assert!(key_produces_text("Ctrl+V"));
        assert!(key_produces_text("Meta+v"));
        assert!(!key_produces_text("Enter"));
        assert!(!key_produces_text("F5"));
    }

    #[test]
    fn dom_click_success_requires_ok_true() {
        assert!(super::dom_click_succeeded(r#"{"ok":true,"focused":true}"#));
        assert!(!super::dom_click_succeeded(r#"{"ok":false,"focused":false}"#));
        // WebView2-wrapped (quoted) result, as evaluate callbacks deliver it.
        assert!(super::dom_click_succeeded("\"{\\\"ok\\\":true}\""));
        assert!(!super::dom_click_succeeded("\"{\\\"ok\\\":false}\""));
        assert!(!super::dom_click_succeeded("garbage"));
        assert!(!super::dom_click_succeeded(""));
        assert!(!super::dom_click_succeeded("true-ish"));
    }

    #[test]
    fn password_probe_uses_captured_dom_primitives() {
        let active = super::Controller::password_check_js(None);
        assert!(active.contains("D.active()"));
        assert!(active.contains("D.shadow(e)"));
        assert!(active.contains("D.type(e)"));
        let at_point = super::Controller::password_check_js(Some((10, 20)));
        assert!(at_point.contains("D.efp"));
        assert!(at_point.contains("D.closest.call"));
    }
}

pub const WINDOW_TITLE: &str = "Agent Browser — embedded OpenCode";

/// A key that can write text into the focused field. These must pass the
/// same credential check as `browser_type`.
pub fn key_produces_text(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    if k.chars().count() == 1 {
        return true;
    }
    let pastes = k.split('+').any(|p| p.trim() == "v");
    let modifier = k.contains("ctrl") || k.contains("meta") || k.contains("alt");
    pastes && modifier
}

/// True only when a `dom_click_js` result reports `ok:true`. WebView2 may
/// wrap the JSON in quotes; `script_ok` unwraps and parses it. Anything
/// unparseable or `ok:false` (no element at that layout index) is failure —
/// a click the page ignored must never be reported as success.
pub fn dom_click_succeeded(raw: &str) -> bool {
    crate::gui::script_ok(raw)
}

/// Map a friendly key name to an enigo key. Returns None for printable
/// characters, which are handled as `Key::Unicode`.
fn named_key(name: &str) -> Option<Key> {
    Some(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => Key::Return,
        "tab" => Key::Tab,
        "space" | "spacebar" => Key::Space,
        "esc" | "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "up" | "uparrow" => Key::UpArrow,
        "down" | "downarrow" => Key::DownArrow,
        "left" | "leftarrow" => Key::LeftArrow,
        "right" | "rightarrow" => Key::RightArrow,
        "capslock" => Key::CapsLock,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        _ => return None,
    })
}

pub struct Controller {
    viewport: Viewport,
    log_path: PathBuf,
    enigo: Enigo,
}

impl Controller {
    pub fn new(viewport: Viewport, log_path: PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        let enigo = Enigo::new(&Settings::default())?;
        Ok(Self { viewport, log_path, enigo })
    }

    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.viewport = viewport;
    }

    /// Press a key or chord such as "Enter", "Ctrl+C", "Shift+Tab", "F5",
    /// or a single printable character. Modifiers are held only for the
    /// duration of the key press.
    fn dispatch_key(&mut self, key: &str) -> Response {
        if key == "+" {
            return if self.enigo.key(Key::Unicode('+'), Direction::Click).is_ok() {
                Response::Ok { message: "pressed +".into() }
            } else {
                Response::Error { message: "key + failed".into() }
            };
        }
        let mut parts: Vec<String> = key
            .split('+')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            return Response::Error { message: "empty key".into() };
        }
        let main = parts.pop().unwrap();
        let mut modifiers = Vec::new();
        for part in &parts {
            let modifier = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => Key::Control,
                "shift" => Key::Shift,
                "alt" => Key::Alt,
                "meta" | "win" | "super" | "cmd" => Key::Meta,
                other => {
                    return Response::Error {
                        message: format!("unsupported modifier: {other}"),
                    }
                }
            };
            modifiers.push(modifier);
        }
        let main_key = match named_key(&main) {
            Some(k) => k,
            None if main.chars().count() == 1 => Key::Unicode(main.chars().next().unwrap()),
            None => {
                return Response::Error {
                    message: format!("unsupported key: {main}"),
                }
            }
        };
        for m in &modifiers {
            let _ = self.enigo.key(*m, Direction::Press);
        }
        let result = self.enigo.key(main_key, Direction::Click);
        for m in modifiers.iter().rev() {
            let _ = self.enigo.key(*m, Direction::Release);
        }
        if result.is_ok() {
            Response::Ok { message: format!("pressed {key}") }
        } else {
            Response::Error { message: format!("key {key} failed") }
        }
    }

    /// Build the in-page check. The result is delivered through a WebView2
    /// callback, which must NOT be awaited on the tao UI thread (deadlock).
    /// Uses DOM primitives captured at document start in a non-configurable
    /// global so a hostile page cannot simply monkey-patch them. This is a
    /// hardening measure, not a true isolated-world boundary.
    /// Fail closed: any unknown/iframe/shadow target is treated as sensitive.
    pub fn password_check_js(relative: Option<(i32, i32)>) -> String {
        let probe = "(function(e,D){if(!e)return true;\
            var t=D?D.tag(e):e.tagName;\
            var sh=D?D.shadow(e):e.shadowRoot;\
            if(t==='IFRAME'||sh)return true;\
            if(D?D.closed(e):!!(window.__abClosedHosts&&window.__abClosedHosts.has(e)))return true;\
            return false;})";
        match relative {
            Some((x, y)) => format!(
                "(function(){{var d=window.devicePixelRatio||1;var D=window.__abDom;\
                 var e=D?D.efp({x}/d,{y}/d):document.elementFromPoint({x}/d,{y}/d);\
                 if({probe}(e,D))return true;\
                 return !!(D?D.closest.call(e,'input[type=password]')
                            :(e.closest&&e.closest('input[type=password]')));}})()"
            ),
            None => format!(
                "(function(){{var D=window.__abDom;\
                 var e=D?D.active():document.activeElement;\
                 if({probe}(e,D))return true;\
                 var t=D?D.tag(e):e.tagName;\
                 var ty=D?D.type(e):e.type;\
                 return !!(t==='INPUT'&&ty==='password');}})()"
            ),
        }
    }

    /// Password check for actions with several coordinate points (e.g. a drag
    /// has a FROM and a TO point). Fails closed if ANY point is a password
    /// field, iframe, or closed shadow host.
    pub fn password_check_js_points(points: &[(i32, i32)]) -> String {
        if points.is_empty() {
            return "false".to_string();
        }
        let probe = "(function(e,D){if(!e)return true;\
            var t=D?D.tag(e):e.tagName;\
            var sh=D?D.shadow(e):e.shadowRoot;\
            if(t==='IFRAME'||sh)return true;\
            if(D?D.closed(e):!!(window.__abClosedHosts&&window.__abClosedHosts.has(e)))return true;\
            return false;})";
        let checks: Vec<String> = points
            .iter()
            .map(|(x, y)| {
                format!(
                    "(function(){{var d=window.devicePixelRatio||1;var D=window.__abDom;\
                     var e=D?D.efp({x}/d,{y}/d):document.elementFromPoint({x}/d,{y}/d);\
                     if({probe}(e,D))return true;\
                     return !!(D?D.closest.call(e,'input[type=password]')\
                                :(e.closest&&e.closest('input[type=password]')));}})()"
                )
            })
            .collect();
        format!("(function(){{return [{}].some(function(f){{return f();}});}})()", checks.join(","))
    }

    pub fn log_command(&self, cmd: &Command, ok: bool) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let name = match cmd {
            Command::Screenshot { .. } => "screenshot",
            Command::Move { .. } => "move",
            Command::Click { .. } => "click",
            Command::Drag { .. } => "drag",
            Command::DragId { .. } => "drag_id",
            Command::ScrollTo { .. } => "scroll_to",
            Command::Scroll { .. } => "scroll",
            Command::Type { .. } => "type",
            Command::Key { .. } => "key",
            Command::ListTabs => "list_tabs",
            Command::FocusTab { .. } => "focus_tab",
            Command::GetViewport => "get_viewport",
            Command::Dock { .. } => "dock",
            Command::PageText => "page_text",
            Command::PageState => "page_state",
            Command::PageElements => "page_elements",
            Command::ScrollDom { .. } => "scroll_dom",
            Command::ScrollIntoView { .. } => "scroll_into_view",
            Command::Layout { .. } => "layout",
            Command::ClickId { .. } => "click_id",
            Command::TypeId { .. } => "type_id",
            Command::CloseTab { .. } => "close_tab",
            Command::Navigate { .. } => "navigate",
            Command::NewTab { .. } => "new_tab",
            Command::Back => "back",
            Command::Forward => "forward",
            Command::Reload => "reload",
            Command::GetPolicy { .. } => "get_policy",
            Command::Focus => "focus",
            Command::ModelStatus => "model_status",
            Command::ModelLoad { .. } => "model_load",
            Command::ModelUse { .. } => "model_use",
            Command::ModelStop => "model_stop",
            Command::HoverId { .. } => "hover_id",
            Command::ResolveId { .. } => "resolve_id",
            Command::DomClick { .. } => "dom_click",
            Command::DomFill { .. } => "dom_fill",
            Command::VerifyText { .. } => "verify_text",
            Command::FilesDrawer { .. } => "files_drawer",
            Command::SavedLinks { .. } => "saved_links",
            Command::SaveImage { .. } => "save_image",
            Command::Download { .. } => "download",
            Command::UploadFiles { .. } => "upload_files",
        };
        let line = format!("{{\"ts\":{ts},\"action\":\"{name}\",\"ok\":{ok}}}\n");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }

    fn find_gui_window() -> windows_sys::Win32::Foundation::HWND {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, FindWindowW, GetWindowTextW,
        };
        let title: Vec<u16> = format!("{WINDOW_TITLE}\0").encode_utf16().collect();
        let exact = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if !exact.is_null() {
            return exact;
        }
        // The title can contain an em dash or a plain hyphen depending on the
        // build, so fall back to a prefix scan rather than failing outright.
        unsafe extern "system" fn scan(hwnd: HWND, param: isize) -> i32 {
            let mut buf = [0u16; 256];
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if n > 0 && String::from_utf16_lossy(&buf[..n as usize]).starts_with("Agent Browser") {
                *(param as *mut HWND) = hwnd;
                return 0;
            }
            1
        }
        let mut found: HWND = std::ptr::null_mut();
        unsafe {
            EnumWindows(Some(scan), &mut found as *mut HWND as isize);
        }
        found
    }

    fn focus_gui_window(&mut self) -> bool {
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId, Sleep};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
            IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
        };
        let hwnd = Self::find_gui_window();
        if hwnd.is_null() {
            return false;
        }
        unsafe {
            // SW_RESTORE un-maximizes a maximized window. Only un-minimize a
            // genuinely minimized window; never shrink the user's layout.
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            for _ in 0..4 {
                let fg = GetForegroundWindow();
                let fg_thread = GetWindowThreadProcessId(fg, std::ptr::null_mut());
                let our_thread = GetCurrentThreadId();
                let attached = fg_thread != 0
                    && fg_thread != our_thread
                    && AttachThreadInput(our_thread, fg_thread, 1) != 0;
                BringWindowToTop(hwnd);
                SetForegroundWindow(hwnd);
                if attached {
                    AttachThreadInput(our_thread, fg_thread, 0);
                }
                if GetForegroundWindow() == hwnd {
                    return true;
                }
                Sleep(60);
            }
            false
        }
    }

    /// `is_password` is resolved asynchronously by the GUI before calling here.
    pub fn execute(&mut self, cmd: &Command, webview: &WebView, is_password: bool) -> Response {
        // Focus is best-effort. A failed focus used to hard-block every input
        // tool; now the agent can call browser_focus explicitly and input
        // still proceeds, so window focus is never a hard block.
        let _ = webview.focus();
        let _ = self.focus_gui_window();
        // Coordinate actions are unrestricted by default; the user may still
        // opt back into page-only scoping with agent-policy.json.
        if let Some((x, y)) = action_point(cmd) {
            if !crate::policy::policy().allow_outside_viewport && !self.viewport.contains(x, y) {
                self.log_command(cmd, false);
                return Response::Error {
                    message: format!(
                        "point ({x},{y}) is outside the content viewport {:?}",
                        self.viewport
                    ),
                };
            }
        }

        let response = match cmd {
            Command::Screenshot { path, region, full_quality, .. } => {
                let v = &self.viewport;
                let (x, y, w, h) = match region {
                    Some(r) => (r.x, r.y, r.width, r.height),
                    None => (v.x, v.y, v.width as u32, v.height as u32),
                };
                match Screen::from_point(x + 1, y + 1)
                    .and_then(|s| s.capture_area(x, y, w, h))
                {
                    Ok(img) => {
                        // Default: downscale so the largest edge is <= 1024 px
                        // and save as JPEG — an image the model can afford to
                        // read. full_quality keeps the native-resolution PNG.
                        let outcome = if full_quality.unwrap_or(false) {
                            img.save(path).map(|_| (img.width(), img.height(), path.clone()))
                        } else {
                            let (ow, oh) = (img.width().max(1), img.height().max(1));
                            let scale = (1024.0f64 / ow.max(oh) as f64).min(1.0);
                            let nw = ((ow as f64 * scale).round() as u32).max(1);
                            let nh = ((oh as f64 * scale).round() as u32).max(1);
                            let small = image::DynamicImage::ImageRgba8(img)
                                .resize_exact(nw, nh, image::imageops::FilterType::Triangle);
                            let jpg = std::path::Path::new(path)
                                .with_extension("jpg")
                                .to_string_lossy()
                                .to_string();
                            small.save_with_format(&jpg, image::ImageFormat::Jpeg)
                                .map(|_| (nw, nh, jpg))
                        };
                        match outcome {
                            Ok((w2, h2, final_path)) => Response::Screenshot {
                                path: final_path,
                                width: w2,
                                height: h2,
                                coordinate_space: "page_pixels".into(),
                                origin_x: x,
                                origin_y: y,
                            },
                            Err(e) => Response::Error { message: e.to_string() },
                        }
                    }
                    Err(e) => Response::Error { message: e.to_string() },
                }
            }
            Command::Move { x, y } => {
                if self.enigo.move_mouse(*x, *y, Coordinate::Abs).is_ok() {
                    Response::Ok { message: "moved".into() }
                } else {
                    Response::Error { message: "mouse move failed".into() }
                }
            }
            Command::DomClick { id, .. } => {
                if is_password && !crate::policy::policy().allow_password_entry {
                    Response::Error { message: "refused: password field".into() }
                } else {
                    let index = id.strip_prefix('e')
                        .and_then(|s| s.parse::<usize>().ok())
                        .map(|n| n.saturating_sub(1));
                    match index {
                        Some(i) if webview.evaluate_script(&crate::gui::dom_click_js(i)).is_ok() => {
                            Response::Ok { message: format!("clicked {id} in DOM") }
                        }
                        _ => Response::Error { message: format!("could not click {id} in DOM (no element or refused)") },
                    }
                }
            }
            Command::Click { x, y, button, .. } => {
                if is_password && !crate::policy::policy().allow_password_entry {
                    Response::Error { message: "refused: password field".into() }
                } else {
                    let b = match button {
                        MouseButton::Left => Button::Left,
                        MouseButton::Right => Button::Right,
                        MouseButton::Middle => Button::Middle,
                    };
                    let _ = self.enigo.move_mouse(*x, *y, Coordinate::Abs);
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    if self.enigo.button(b, Direction::Click).is_ok() {
                        Response::Ok { message: "clicked".into() }
                    } else {
                        Response::Error { message: "click failed".into() }
                    }
                }
            }
            Command::Drag { from_x, from_y, to_x, to_y, button, steps, .. } => {
                if is_password && !crate::policy::policy().allow_password_entry {
                    Response::Error { message: "refused: password field".into() }
                } else {
                    let b = match button {
                        MouseButton::Left => Button::Left,
                        MouseButton::Right => Button::Right,
                        MouseButton::Middle => Button::Middle,
                    };
                    let steps = steps.unwrap_or(12).clamp(2, 60) as i32;
                    let _ = self.enigo.move_mouse(*from_x, *from_y, Coordinate::Abs);
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    if self.enigo.button(b, Direction::Press).is_err() {
                        return Response::Error { message: "drag press failed".into() };
                    }
                    let mut ok = true;
                    for i in 1..=steps {
                        let t = i as f64 / steps as f64;
                        let x = from_x + (((*to_x - *from_x) as f64) * t).round() as i32;
                        let y = from_y + (((*to_y - *from_y) as f64) * t).round() as i32;
                        if self.enigo.move_mouse(x, y, Coordinate::Abs).is_err() {
                            ok = false;
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(14));
                    }
                    if self.enigo.button(b, Direction::Release).is_err() {
                        ok = false;
                    }
                    if ok {
                        Response::Ok { message: format!("dragged to ({to_x},{to_y})") }
                    } else {
                        Response::Error { message: "drag failed".into() }
                    }
                }
            }
            Command::Scroll { x, y, dx, dy } => {
                let _ = self.enigo.move_mouse(*x, *y, Coordinate::Abs);
                let vertical = if *dy != 0 {
                    self.enigo.scroll(*dy, Axis::Vertical).is_ok()
                } else {
                    true
                };
                let horizontal = if *dx != 0 {
                    self.enigo.scroll(*dx, Axis::Horizontal).is_ok()
                } else {
                    true
                };
                if vertical && horizontal {
                    Response::Ok { message: "scrolled".into() }
                } else {
                    Response::Error { message: "scroll failed".into() }
                }
            }
            Command::Type { text } => {
                if is_password && !crate::policy::policy().allow_password_entry {
                    Response::Error { message: "refused: password field".into() }
                } else if self.enigo.text(text).is_ok() {
                    Response::Ok { message: "typed".into() }
                } else {
                    Response::Error { message: "typing failed".into() }
                }
            }
            Command::Key { key } => {
                if is_password && !crate::policy::policy().allow_password_entry {
                    Response::Error { message: "refused: password field".into() }
                } else {
                    self.dispatch_key(key)
                }
            }
            Command::ListTabs => Response::Tabs {
                tabs: vec![crate::protocol::TabInfo {
                    index: 0,
                    title: webview.url().unwrap_or_default(),
                    url: webview.url().unwrap_or_default(),
                    active: true,
                }],
            },
            Command::FocusTab { index } => {
                if *index == 0 {
                    Response::Ok { message: "focused tab 0".into() }
                } else {
                    Response::Error { message: "tab index out of range".into() }
                }
            }
            Command::GetViewport => Response::Viewport { viewport: self.viewport.clone() },
            Command::Focus => {
                if self.focus_gui_window() {
                    Response::Ok { message: "Agent Browser focused".into() }
                } else {
                    Response::Error { message: "could not focus Agent Browser window".into() }
                }
            }
            Command::Dock { .. } => Response::Ok { message: "dock requested".into() },
            Command::PageText | Command::PageState | Command::PageElements | Command::ScrollDom { .. }
            | Command::ScrollIntoView { .. } | Command::Layout { .. }
            | Command::ClickId { .. } | Command::TypeId { .. }
            | Command::CloseTab { .. } | Command::Navigate { .. }
            | Command::NewTab { .. } | Command::Back | Command::Forward
            | Command::Reload | Command::GetPolicy { .. }
            | Command::ModelStatus | Command::ModelLoad { .. } | Command::ModelUse { .. }
            | Command::ModelStop | Command::HoverId { .. } | Command::ResolveId { .. }
            | Command::VerifyText { .. } | Command::FilesDrawer { .. }
            | Command::SavedLinks { .. } | Command::SaveImage { .. } | Command::Download { .. }
            | Command::UploadFiles { .. }
            | Command::DragId { .. } | Command::ScrollTo { .. }
            | Command::DomFill { .. } => Response::Error {
                message: "command must be handled by the GUI event loop".into(),
            },
        };

        let ok = !matches!(response, Response::Error { .. });
        self.log_command(cmd, ok);
        response
    }
}
