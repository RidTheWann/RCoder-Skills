//! RCoder Runtime desktop tray companion.
//!
//! This is a native, host-agnostic mini application. It follows the Runtime
//! session records written by the shared local RCoder MCP process, so it works
//! for every host that launches that MCP server (OpenCode, Claude Code, Codex,
//! Gemini, Copilot, and the other integrations listed in the README).
//!
//! Behavior:
//!   * On launch the window is visible.
//!   * Closing the window while a Runtime session is active hides it into the
//!     system tray instead of exiting.
//!   * Closing the window with no active session exits.
//!   * When the last active session ends, the application exits by itself and
//!     the tray icon disappears with it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Parser;
use rcoder_desktop_core::{DesktopSessionWatch, SessionPhase};

const POLL_INTERVAL: Duration = Duration::from_millis(750);
const STARTUP_GRACE: Duration = Duration::from_secs(15);

#[derive(Parser, Debug)]
#[command(
    name = "rcoder-desktop",
    about = "RCoder Runtime desktop tray companion"
)]
struct Args {
    /// Project whose Runtime sessions should be followed.
    #[arg(long, default_value = ".")]
    project: PathBuf,

    /// Run without any GUI (useful for servers and automated tests).
    #[arg(long)]
    headless: bool,
}

fn disabled() -> bool {
    std::env::var("RCODER_DESKTOP_DISABLE")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Accept either a filesystem path or a `file://` URL for `--project`.
/// Other URL schemes are rejected; the resolved path is still canonicalized
/// before any session state is read.
fn resolve_project(raw: &Path) -> Result<PathBuf> {
    let text = raw.to_string_lossy();
    if let Ok(parsed) = url::Url::parse(&text) {
        if parsed.scheme() == "file" {
            return parsed
                .to_file_path()
                .map_err(|_| anyhow::anyhow!("invalid file URL for --project: {text}"));
        }
        anyhow::bail!("--project must be a path or a file:// URL, got: {text}");
    }
    Ok(raw.to_path_buf())
}

fn main() -> Result<()> {
    let args = Args::parse();
    if disabled() {
        return Ok(());
    }

    let requested = resolve_project(&args.project)?;
    let project = requested.canonicalize().unwrap_or(requested);
    let mut watch = DesktopSessionWatch::new(project);

    if args.headless {
        return run_headless(&mut watch);
    }

    #[cfg(feature = "gui")]
    {
        run_gui(watch);
        Ok(())
    }

    #[cfg(not(feature = "gui"))]
    {
        // A build without the `gui` feature (ordinary workspace tests) still
        // does useful work: it follows the session and exits on completion.
        run_headless(&mut watch)
    }
}

fn run_headless(watch: &mut DesktopSessionWatch) -> Result<()> {
    let started = Instant::now();
    loop {
        match watch.poll()? {
            SessionPhase::Active => {}
            SessionPhase::Ended => break,
            SessionPhase::Idle => {
                if started.elapsed() >= STARTUP_GRACE {
                    break;
                }
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

#[cfg(feature = "gui")]
mod gui {
    use super::*;

    use tao::{
        event::{Event, StartCause, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder},
        window::WindowBuilder,
    };
    use tray_icon::{
        Icon, TrayIcon, TrayIconBuilder, TrayIconEvent,
        menu::{Menu, MenuEvent, MenuId, MenuItem},
    };

    enum UserEvent {
        Poll,
    }

    const SHOW_ID: &str = "rcoder-desktop-show";
    const QUIT_ID: &str = "rcoder-desktop-quit";

    fn icon() -> Result<Icon> {
        const SIZE: u32 = 32;
        let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let inside = (6..26).contains(&x) && (6..26).contains(&y);
                let pixel = if inside {
                    if (x + y) % 9 < 3 {
                        [244, 243, 250, 255]
                    } else {
                        [124, 58, 237, 255]
                    }
                } else {
                    [0, 0, 0, 0]
                };
                rgba.extend_from_slice(&pixel);
            }
        }
        Icon::from_rgba(rgba, SIZE, SIZE).map_err(anyhow::Error::from)
    }

    fn build_tray() -> Result<TrayIcon> {
        let show = MenuItem::with_id(MenuId::new(SHOW_ID), "Open RCoder Runtime", true, None);
        let quit = MenuItem::with_id(MenuId::new(QUIT_ID), "Quit RCoder Runtime", true, None);
        let menu = Menu::new();
        menu.append(&show)?;
        menu.append(&quit)?;
        TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("RCoder Runtime - session active")
            .with_icon(icon()?)
            .build()
            .map_err(anyhow::Error::from)
    }

    pub(super) fn run_gui(mut watch: DesktopSessionWatch) {
        let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
        let proxy = event_loop.create_proxy();

        let window = match WindowBuilder::new()
            .with_title("RCoder Runtime - session active")
            .with_inner_size(tao::dpi::LogicalSize::new(380u32, 220u32))
            .build(&event_loop)
        {
            Ok(window) => window,
            Err(error) => {
                eprintln!("RCoder Desktop could not create its window: {error}");
                return;
            }
        };

        std::thread::spawn(move || {
            loop {
                std::thread::sleep(POLL_INTERVAL);
                let _ = proxy.send_event(UserEvent::Poll);
            }
        });

        let mut tray: Option<TrayIcon> = None;
        let window = window;
        let started = Instant::now();

        event_loop.run(move |event, _target, control_flow| {
            *control_flow = ControlFlow::Wait;

            match event {
                Event::NewEvents(StartCause::Init) => match build_tray() {
                    // Created on the same thread as the event loop, which is
                    // required by the GTK and Win32 tray backends.
                    Ok(created) => tray = Some(created),
                    Err(error) => eprintln!("RCoder Desktop tray unavailable: {error}"),
                },
                Event::UserEvent(UserEvent::Poll) => {
                    // Keep the icon owned by the event loop for the whole
                    // session; dropping it would remove the tray entry.
                    let _ = &tray;
                    while let Ok(event) = MenuEvent::receiver().try_recv() {
                        match event.id().as_ref() {
                            SHOW_ID => {
                                window.set_visible(true);
                                window.set_focus();
                            }
                            QUIT_ID => *control_flow = ControlFlow::Exit,
                            _ => {}
                        }
                    }
                    while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                        if let TrayIconEvent::Click {
                            button: tray_icon::MouseButton::Left,
                            button_state: tray_icon::MouseButtonState::Up,
                            ..
                        } = event
                        {
                            window.set_visible(true);
                            window.set_focus();
                        }
                    }
                    match watch.poll() {
                        Ok(SessionPhase::Active) => {}
                        Ok(SessionPhase::Ended) => *control_flow = ControlFlow::Exit,
                        Ok(SessionPhase::Idle) => {
                            if !watch.has_active_session() && started.elapsed() >= STARTUP_GRACE {
                                *control_flow = ControlFlow::Exit;
                            }
                        }
                        Err(error) => eprintln!("RCoder Desktop session watch: {error}"),
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    window_id,
                    ..
                } if window_id == window.id() => {
                    // Decide from a fresh read: the companion may have written
                    // its first session record just before the close event.
                    if let Err(error) = watch.poll() {
                        eprintln!("RCoder Desktop session watch: {error}");
                    }
                    if watch.should_stay_in_tray() {
                        // Keep the session alive in the tray; the periodic
                        // watch will exit the process when the session ends.
                        window.set_visible(false);
                    } else {
                        *control_flow = ControlFlow::Exit;
                    }
                }
                _ => {}
            }
        });
    }
}

#[cfg(feature = "gui")]
use gui::run_gui;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_accepts_plain_paths() {
        assert_eq!(
            resolve_project(Path::new("/tmp/rcoder-project")).unwrap(),
            PathBuf::from("/tmp/rcoder-project")
        );
    }

    #[test]
    fn project_accepts_file_urls() {
        #[cfg(unix)]
        {
            assert_eq!(
                resolve_project(Path::new("file:///tmp/rcoder-project")).unwrap(),
                PathBuf::from("/tmp/rcoder-project")
            );
        }
    }

    #[test]
    fn project_rejects_other_url_schemes() {
        assert!(resolve_project(Path::new("https://example.com/project")).is_err());
    }
}
