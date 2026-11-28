//! Host-agnostic session watch for the RCoder desktop tray application.
//!
//! RCoder Runtime records one JSON session per local RCoder MCP process under
//! `<project>/.rcoder/runtime/sessions/`. Every host that launches the shared
//! MCP server (OpenCode, Claude Code, Codex, Gemini, Copilot, and the other
//! integrations listed in the README) produces the same records. This crate
//! reads those records without touching any host-specific API, so a single
//! desktop application can follow the session lifecycle of every host.
//!
//! The watch is deliberately fail-closed about storage (symlinked or malformed
//! state is ignored) and fail-open about behavior (no session means the desktop
//! application simply exits; it never creates Runtime state of its own).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct SessionRecord {
    state: String,
}

/// Observable phase of the watched Runtime sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    /// No active session has been observed yet.
    Idle,
    /// At least one Runtime session is active.
    Active,
    /// An active session was observed previously and has now ended.
    /// This is emitted once; subsequent polls return [`SessionPhase::Idle`].
    Ended,
}

/// Watches the Runtime session records of one project.
///
/// The watch never writes to the session store. It only reads `*.json` records
/// and refuses symlinked state components, matching the core Runtime session
/// storage rules.
pub struct DesktopSessionWatch {
    project_root: PathBuf,
    active: bool,
    seen_active: bool,
}

impl DesktopSessionWatch {
    pub fn new(project_root: PathBuf) -> Self {
        Self {
            project_root,
            active: false,
            seen_active: false,
        }
    }

    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    pub fn sessions_dir(&self) -> PathBuf {
        sessions_dir_for_project(&self.project_root)
    }

    /// Whether an active session is known from the most recent poll.
    pub fn has_active_session(&self) -> bool {
        self.active
    }

    /// Desktop policy: keep the process alive in the tray only while a
    /// Runtime session is active.
    pub fn should_stay_in_tray(&self) -> bool {
        self.active
    }

    /// Read the session store once and advance the state machine.
    pub fn poll(&mut self) -> Result<SessionPhase> {
        let ids = read_active_session_ids(&self.project_root)?;
        if !ids.is_empty() {
            self.active = true;
            self.seen_active = true;
            return Ok(SessionPhase::Active);
        }
        let was_active = self.active;
        self.active = false;
        if was_active && self.seen_active {
            Ok(SessionPhase::Ended)
        } else {
            Ok(SessionPhase::Idle)
        }
    }
}

/// Location of the session records for a project.
pub fn sessions_dir_for_project(project_root: &Path) -> PathBuf {
    project_root
        .join(".rcoder")
        .join("runtime")
        .join("sessions")
}

/// List the ids of sessions whose persisted state is `active`.
///
/// The `.rcoder`, `runtime`, and `sessions` components must be real
/// directories, never symlinks. Missing directories are reported as an empty
/// list, because a Runtime that has not started yet is not an error.
pub fn read_active_session_ids(project_root: &Path) -> Result<Vec<String>> {
    let root = project_root
        .canonicalize()
        .with_context(|| format!("cannot resolve project root: {}", project_root.display()))?;
    if !root.is_dir() {
        anyhow::bail!("project root is not a directory");
    }

    let mut current = root;
    for component in [".rcoder", "runtime", "sessions"] {
        current = current.join(component);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            anyhow::bail!(
                "refusing to inspect non-directory or symlink at {}",
                current.display()
            );
        }
    }

    let mut active = Vec::new();
    for entry in fs::read_dir(&current)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        let bytes = fs::read(&path)?;
        let record: SessionRecord = match serde_json::from_slice(&bytes) {
            Ok(record) => record,
            Err(_) => continue,
        };
        if record.state == "active" {
            if let Some(id) = path.file_stem().and_then(|value| value.to_str()) {
                active.push(id.to_string());
            }
        }
    }
    active.sort();
    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("rcoder-desktop-core-{}-{id}", std::process::id()));
            fs::create_dir_all(&root).expect("create fixture root");
            Self { root }
        }

        fn sessions_dir(&self) -> PathBuf {
            sessions_dir_for_project(&self.root)
        }

        fn write_session(&self, id: &str, state: &str) {
            let dir = self.sessions_dir();
            fs::create_dir_all(&dir).expect("create sessions dir");
            fs::write(
                dir.join(format!("{id}.json")),
                format!(r#"{{"state":"{state}"}}"#),
            )
            .expect("write session");
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn no_session_store_is_idle() {
        let fixture = Fixture::new();
        assert!(read_active_session_ids(&fixture.root).unwrap().is_empty());
        let mut watch = DesktopSessionWatch::new(fixture.root.clone());
        assert_eq!(watch.poll().unwrap(), SessionPhase::Idle);
        assert!(!watch.has_active_session());
        assert!(!watch.should_stay_in_tray());
    }

    #[test]
    fn active_session_enters_tray_state() {
        let fixture = Fixture::new();
        fixture.write_session("a", "active");
        let mut watch = DesktopSessionWatch::new(fixture.root.clone());
        assert_eq!(watch.poll().unwrap(), SessionPhase::Active);
        assert!(watch.has_active_session());
        assert!(watch.should_stay_in_tray());
        assert_eq!(watch.poll().unwrap(), SessionPhase::Active);
    }

    #[test]
    fn ending_session_is_reported_once() {
        let fixture = Fixture::new();
        fixture.write_session("a", "active");
        let mut watch = DesktopSessionWatch::new(fixture.root.clone());
        assert_eq!(watch.poll().unwrap(), SessionPhase::Active);

        fs::write(
            fixture.sessions_dir().join("a.json"),
            r#"{"state":"stopped"}"#,
        )
        .unwrap();
        assert_eq!(watch.poll().unwrap(), SessionPhase::Ended);
        assert!(!watch.has_active_session());
        assert_eq!(watch.poll().unwrap(), SessionPhase::Idle);
    }

    #[test]
    fn one_active_session_keeps_tray_when_others_stop() {
        let fixture = Fixture::new();
        fixture.write_session("a", "active");
        fixture.write_session("b", "active");
        let mut watch = DesktopSessionWatch::new(fixture.root.clone());
        assert_eq!(watch.poll().unwrap(), SessionPhase::Active);

        fs::write(
            fixture.sessions_dir().join("a.json"),
            r#"{"state":"stopped"}"#,
        )
        .unwrap();
        assert_eq!(watch.poll().unwrap(), SessionPhase::Active);
        assert!(watch.should_stay_in_tray());

        fs::write(
            fixture.sessions_dir().join("b.json"),
            r#"{"state":"stopped"}"#,
        )
        .unwrap();
        assert_eq!(watch.poll().unwrap(), SessionPhase::Ended);
    }

    #[test]
    fn malformed_and_symlinked_records_are_ignored() {
        let fixture = Fixture::new();
        let dir = fixture.sessions_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("bad.json"), "not json").unwrap();
        let ids = read_active_session_ids(&fixture.root).unwrap();
        assert!(ids.is_empty());

        #[cfg(unix)]
        {
            let outside = fixture.root.join("outside.json");
            fs::write(&outside, r#"{"state":"active"}"#).unwrap();
            std::os::unix::fs::symlink(&outside, dir.join("linked.json")).unwrap();
            assert!(read_active_session_ids(&fixture.root).unwrap().is_empty());
        }
    }

    #[test]
    fn symlinked_state_directory_is_refused() {
        #[cfg(unix)]
        {
            let fixture = Fixture::new();
            let real = fixture.root.join("real-sessions");
            fs::create_dir_all(&real).unwrap();
            fs::write(real.join("a.json"), r#"{"state":"active"}"#).unwrap();
            let rcoder = fixture.root.join(".rcoder");
            let runtime = rcoder.join("runtime");
            fs::create_dir_all(&runtime).unwrap();
            std::os::unix::fs::symlink(&real, runtime.join("sessions")).unwrap();
            assert!(read_active_session_ids(&fixture.root).is_err());
        }
    }
}
