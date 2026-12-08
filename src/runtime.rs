//! Bundled runtime discovery.
//!
//! The installer ships a private Python runtime so the Visual Observer MCP
//! server works on a machine that has never had Python installed. Nothing
//! here changes the user's machine-wide configuration: the interpreter is
//! resolved next to the executable and is only ever used by path.
//!
//! The agent harness (OpenCode) and LLM weights are deliberately not bundled.
//! The harness is chosen and installed by the user; the app only provides the
//! MCP servers that the harness talks to.

use std::path::{Path, PathBuf};

/// A tool runtime that ships inside the application folder.
#[derive(Debug, Clone)]
pub struct BundledRuntime {
    root: PathBuf,
}

impl BundledRuntime {
    /// Look for the bundled runtime next to the application root.
    pub fn discover(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    /// The private Python interpreter, when the installer shipped one.
    pub fn python(&self) -> Option<PathBuf> {
        let exe = self.root.join("runtime").join("python").join("python.exe");
        exe.is_file().then_some(exe)
    }

    /// The interpreter used to run the Visual Observer.
    ///
    /// The bundled interpreter wins when it is present; otherwise the system
    /// `python` is used so a development checkout keeps working.
    pub fn python_interpreter(&self) -> String {
        match self.python() {
            Some(exe) => exe.to_string_lossy().into_owned(),
            None => "python".to_string(),
        }
    }

    /// The command that runs a Python script: interpreter plus script.
    pub fn python_script(&self, script: &Path) -> (String, Vec<String>) {
        (
            self.python_interpreter(),
            vec![script.to_string_lossy().into_owned()],
        )
    }

    /// Environment variables that put the bundled runtime on `PATH`, so a
    /// terminal opened by the app can call the same interpreter.
    pub fn terminal_environment(&self) -> Vec<(String, String)> {
        let Some(python) = self.python() else {
            return Vec::new();
        };
        let Some(dir) = python.parent() else {
            return Vec::new();
        };
        let existing = std::env::var("PATH").unwrap_or_default();
        let path = if existing.is_empty() {
            dir.to_string_lossy().into_owned()
        } else {
            format!("{};{}", dir.to_string_lossy(), existing)
        };
        vec![("PATH".to_string(), path)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_bundle_falls_back_to_the_system_python() {
        let runtime = BundledRuntime::discover(Path::new("Z:/definitely-not-installed"));
        assert!(runtime.python().is_none());
        assert_eq!(runtime.python_interpreter(), "python");
        assert!(runtime.terminal_environment().is_empty());
    }

    #[test]
    fn a_bundled_python_is_found_and_used() {
        let temp = std::env::temp_dir().join("agent-browser-runtime-test");
        let dir = temp.join("runtime").join("python");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("python.exe");
        std::fs::write(&exe, b"stub").unwrap();

        let runtime = BundledRuntime::discover(&temp);
        assert_eq!(runtime.python().as_deref(), Some(exe.as_path()));
        assert_eq!(runtime.python_interpreter(), exe.to_string_lossy());
        assert!(runtime.python_interpreter().ends_with("python.exe"));

        let (program, args) = runtime.python_script(Path::new("C:/app/observer/run.py"));
        assert_eq!(program, exe.to_string_lossy());
        assert_eq!(args, vec!["C:/app/observer/run.py".to_string()]);

        let env = runtime.terminal_environment();
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].0, "PATH");
        assert!(env[0].1.contains("python.exe") || env[0].1.contains("runtime\\python"));

        std::fs::remove_dir_all(&temp).ok();
    }
}
