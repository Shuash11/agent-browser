//! IPC protocol between the MCP bridge process and the GUI process.
//!
//! All coordinates are in *screen* pixels. The GUI validates them against the
//! content WebView viewport before executing any input action.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Viewport {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Viewport {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Physical-screen rectangle for a region screenshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScreenshotRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Capture the content viewport (or one element region) to an image.
    /// Default is a downscaled JPEG the model can afford to read;
    /// full_quality keeps the native-resolution PNG.
    Screenshot {
        path: String,
        /// Layout ID to capture (the GUI resolves it to a region).
        id: Option<String>,
        region: Option<ScreenshotRegion>,
        full_quality: Option<bool>,
    },
    Move { x: i32, y: i32 },
    Click { x: i32, y: i32, button: MouseButton, verify: Option<bool> },
    Scroll { x: i32, y: i32, dx: i32, dy: i32 },
    /// Real OS drag: press at the from-point, interpolated moves, release at
    /// the to-point. The GUI may rewrite page-space drags to the JS path.
    Drag {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        button: MouseButton,
        steps: Option<u32>,
        space: Option<String>,
    },
    /// Synthetic in-page drag between two cached layout elements.
    DragId { from: String, to: String, steps: Option<u32> },
    /// Scroll a cached layout element into centre view.
    ScrollTo { id: String },
    /// Type text at the current focus. Password fields are rejected by policy.
    Type { text: String },
    /// Press a named key (e.g. "Enter", "Ctrl+L", "Escape").
    Key { key: String },
    ListTabs,
    FocusTab { index: usize },
    GetViewport,
    /// Dock the terminal panel left or bottom (or toggle).
    Dock { mode: String },
    /// Visible page text as plain text (cheaper than a screenshot).
    PageText,
    /// Structured page state: media elements, dialogs, progress, controls.
    PageState,
    /// Visible interactive elements with screen-space centres.
    PageElements,
    /// Scroll the document with JS pixels instead of OS wheel ticks.
    ScrollDom { dx: i32, dy: i32 },
    /// Scroll an element containing the given text into view.
    ScrollIntoView { text: String },
    /// Return the harness-cached layout snapshot (optionally refreshed).
    Layout { refresh: bool },
    /// Click an element by its cached layout ID.
    ClickId { id: String, verify: Option<bool> },
    /// Type into an element by its cached layout ID.
    TypeId { id: String, text: String },
    /// Close a tab by its stable index.
    CloseTab { index: usize },
    /// Navigate the active tab to a URL. Any parseable scheme is accepted.
    Navigate { url: String },
    /// Open a new tab, optionally loading a URL into it.
    NewTab { url: Option<String> },
    /// Go back in the active tab's history.
    Back,
    /// Go forward in the active tab's history.
    Forward,
    /// Reload the active tab.
    Reload,
    /// Return the current agent autonomy policy as JSON, optionally reloading it.
    GetPolicy { reload: bool },
    /// Bring the Agent Browser window to the foreground.
    Focus,
    /// Return local model status as JSON.
    ModelStatus,
    /// Load a GGUF file into the bundled local server.
    ModelLoad { path: String },
    /// Restore the previously configured OpenCode model or switch to the local GGUF.
    ModelUse { provider: String },
    /// Stop the local model server.
    ModelStop,
    /// Move the real cursor to a layout element atomically in the GUI.
    HoverId { id: String },
    /// Resolve a layout ID to screen coordinates without returning the full layout.
    ResolveId { id: String, refresh: bool },
    /// Click a layout element directly in the DOM (no OS cursor movement).
    /// verify:true reports whether the page changed after the click.
    DomClick { id: String, verify: Option<bool> },
    /// Fill a text input or contenteditable in the DOM with proper input events.
    DomFill { id: Option<String>, target: Option<String>, text: String },
    /// Read back the focused element after typing; reports focus_not_acquired.
    VerifyText { text: String },
    /// Toggle the shared-files drawer over the active page.
    FilesDrawer { open: Option<bool> },
    /// Read the user's saved account links (label + URL only, never
    /// credentials). Read-only: only the GUI Settings tab can write.
    SavedLinks { query: Option<String> },
    /// Save an in-page image (including blob:/data: sources) to the downloads folder.
    SaveImage { id: String, filename: Option<String> },
    /// Download any web file (audio, PDF, images, documents) through the browser session.
    Download { url: String, filename: Option<String> },
    /// Attach local file(s) to the page's file input without the native
    /// picker. Paths are absolute local file paths read by the GUI.
    UploadFiles { paths: Vec<String>, selector: Option<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Response {
    Ok { message: String },
    Screenshot {
        path: String,
        width: u32,
        height: u32,
        /// Coordinate space of the PNG pixels (CSS page pixels).
        coordinate_space: String,
        /// Physical-screen origin of the captured viewport.
        origin_x: i32,
        origin_y: i32,
    },
    Tabs { tabs: Vec<TabInfo> },
    Viewport { viewport: Viewport },
    /// Text result from a page query (JSON string for structured results).
    Text { text: String },
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TabInfo {
    pub index: usize,
    pub title: String,
    pub url: String,
    pub active: bool,
}

/// One step inside a `browser_act` sequence. Only `op` is required; unused
/// fields are ignored, so the model has a single flat shape to emit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default, rmcp::schemars::JsonSchema)]
pub struct ActStep {
    /// navigate | click_id | type_id | key | scroll | text | layout | wait
    pub op: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub dx: Option<i32>,
    #[serde(default)]
    pub dy: Option<i32>,
    #[serde(default)]
    pub ms: Option<u64>,
    /// navigate only: set true to replace the current tab. Default is a new tab.
    #[serde(default)]
    pub reuse: Option<bool>,
}

/// Actions that carry coordinates and must be checked against the viewport.
/// For drags this is the FROM point; the TO point is checked separately so a
/// drag cannot start or end inside harness chrome.
pub fn action_point(cmd: &Command) -> Option<(i32, i32)> {
    match cmd {
        Command::Move { x, y }
        | Command::Click { x, y, .. }
        | Command::Scroll { x, y, .. } => Some((*x, *y)),
        Command::Drag { from_x, from_y, .. } => Some((*from_x, *from_y)),
        _ => None,
    }
}

/// Second coordinate point of an action, when it has one (drag TO point).
pub fn action_point_secondary(cmd: &Command) -> Option<(i32, i32)> {
    match cmd {
        Command::Drag { to_x, to_y, .. } => Some((*to_x, *to_y)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_contains_strict_bounds() {
        let v = Viewport { x: 100, y: 200, width: 800, height: 600 };
        assert!(v.contains(100, 200));
        assert!(v.contains(899, 799));
        assert!(!v.contains(99, 200));
        assert!(!v.contains(900, 799));
        assert!(!v.contains(500, 800));
    }

    #[test]
    fn coordinate_actions_are_identified() {
        let click = Command::Click { x: 5, y: 9, button: MouseButton::Left, verify: None };
        assert_eq!(action_point(&click), Some((5, 9)));
        assert_eq!(action_point(&Command::Type { text: "hi".into() }), None);
    }

    #[test]
    fn drag_points_are_identified() {
        let drag = Command::Drag {
            from_x: 1, from_y: 2, to_x: 30, to_y: 40,
            button: MouseButton::Left, steps: None, space: None,
        };
        assert_eq!(action_point(&drag), Some((1, 2)));
        assert_eq!(action_point_secondary(&drag), Some((30, 40)));
    }

    #[test]
    fn command_round_trip() {
        let cmd = Command::Click { x: 12, y: 34, button: MouseButton::Right, verify: Some(true) };
        let json = serde_json::to_string(&cmd).unwrap();
        let back: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cmd);
    }

    #[test]
    fn navigate_command_round_trip() {
        let cmd = Command::Navigate { url: "https://example.com".into() };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains("navigate"));
        let back: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cmd);
    }

    #[test]
    fn response_round_trip() {
        let r = Response::Error { message: "outside viewport".into() };
        let json = serde_json::to_string(&r).unwrap();
        let back: Response = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }
}
