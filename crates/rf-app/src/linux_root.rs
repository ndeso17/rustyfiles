//! A window of rustyfiles as root, opened from Settings › Advanced › "A window as root" (the user's request, 2026-12-24: the whole
//! program with administrator rights, nothing filtered or sandboxed).
//!
//! The password is the desktop's own question: `pkexec` asks it through the polkit agent (the agent the session already runs, the one
//! Bayu's own "open folders as an administrator" uses), so the password never passes through rustyfiles, is never kept, and there is
//! no askpass helper to install. pkexec keeps only a short list of the caller's variables (DISPLAY among them), so everything else the
//! window needs goes as `env` arguments.
//!
//! WHY THE ROOT RUN KEEPS ITS OWN FOLDERS (`HOME=/root` and the XDG ones): they are what the program writes *as root*. Pointed at the
//! user's home, the first settings save or thumbnail cache would leave root-owned files there, and the user's own window would then
//! fail to write them. Its own folders also give the root run its own single-instance guard, so this window is a second instance
//! rather than a folder handed to the running one.
//!
//! The session's `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY` are passed on because there is no window without them (the compositor's
//! socket lives there), and they cannot be made up.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, AppContext};
use parking_lot::Mutex;

use crate::t;

/// A root window of ours is starting, open, or was open since the last look (the switch's state: a start, not a setting).
static OPEN: AtomicBool = AtomicBool::new(false);
/// How the last start went, shown under the switch as `admin_helper`'s note is.
static NOTE: Mutex<Option<String>> = Mutex::new(None);

/// The name of the program that asks the password (polkit's own; not a dependency of ours).
const PKEXEC: &str = "pkexec";

/// Whether a root window is open (best effort: it is worked out in the background, so the switch catches up on the next redraw).
pub fn opened() -> bool {
    OPEN.load(Ordering::Relaxed)
}

pub fn note() -> Option<String> {
    NOTE.lock().clone()
}

/// What the root run gets of the session: the variables that cannot be made up, and nothing of the user's folders (see the module's
/// comment). Read from this process's own environment, which is the session's.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Session {
    pub runtime_dir: Option<String>,
    pub wayland: Option<String>,
    pub display: Option<String>,
    pub xauthority: Option<String>,
}

impl Session {
    pub fn current() -> Self {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Self { runtime_dir: get("XDG_RUNTIME_DIR"), wayland: get("WAYLAND_DISPLAY"), display: get("DISPLAY"), xauthority: get("XAUTHORITY") }
    }
}

/// The command that starts the window: `pkexec env HOME=/root … <exe> [folder]`. Pure, so a test can read it.
pub fn argv(exe: &Path, session: &Session, folder: Option<&Path>) -> Vec<String> {
    let mut a = vec![PKEXEC.to_string(), "env".to_string(), "HOME=/root".to_string(), "XDG_CONFIG_HOME=/root/.config".to_string(), "XDG_DATA_HOME=/root/.local/share".to_string(), "XDG_CACHE_HOME=/root/.cache".to_string()];
    if let Some(v) = &session.runtime_dir {
        a.push(format!("XDG_RUNTIME_DIR={v}"));
    }
    if let Some(v) = &session.wayland {
        a.push(format!("WAYLAND_DISPLAY={v}"));
    }
    if let Some(v) = &session.display {
        a.push(format!("DISPLAY={v}"));
    }
    if let Some(v) = &session.xauthority {
        a.push(format!("XAUTHORITY={v}"));
    }
    a.push(exe.display().to_string());
    if let Some(f) = folder {
        a.push(f.display().to_string());
    }
    a
}

/// Opens the window in the folder the program was started in (the window's own start folder otherwise). The question stands in for
/// this program until it is answered, so it is asked on the background executor: the settings window keeps drawing (the note under
/// the switch waits for no interface thread, as everything else here does).
pub fn open(cx: &mut App) {
    let Ok(exe) = std::env::current_exe() else {
        *NOTE.lock() = Some(t!("Not opened: this program's own path is unknown.").to_string());
        return;
    };
    let folder = std::env::current_dir().ok();
    let argv = argv(&exe, &Session::current(), folder.as_deref());
    let mut it = argv.into_iter();
    let Some(program) = it.next() else { return };
    let rest: Vec<String> = it.collect();
    *NOTE.lock() = None;
    OPEN.store(true, Ordering::Relaxed);
    cx.spawn(async move |cx| {
        let out = cx
            .background_spawn(async move {
                std::process::Command::new(program).args(rest).output().map(|o| o.status.code().unwrap_or(-1))
            })
            .await;
        let note = match out {
            Err(e) => {
                log::warn!("root window: {e}");
                Some(t!("Not opened: no pkexec to ask the password with (is polkit installed?).").to_string())
            }
            Ok(0) => None,
            // pkexec's own codes: 126 the question was put away, 127 the request was refused (or no agent answered it), 125 pkexec
            // itself failed, 122 wrong use
            Ok(126) => Some(t!("Not opened: the password question was put away.").to_string()),
            Ok(code) => {
                log::warn!("root window: pkexec ended with {code}");
                Some(t!("Not opened: the request was refused, or no authentication agent answered it.").to_string())
            }
        };
        OPEN.store(false, Ordering::Relaxed);
        *NOTE.lock() = note;
        let _ = cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/usr/bin/rustyfiles";

    fn session() -> Session {
        Session {
            runtime_dir: Some("/run/user/1001".into()),
            wayland: Some("bayu-0".into()),
            display: Some(":1".into()),
            xauthority: None,
        }
    }

    /// The password question comes first and the program last, with the session's own variables and nothing of the user's home.
    #[test]
    fn the_command_asks_pkexec_for_the_password_and_the_window_in_the_session() {
        let a = argv(Path::new(EXE), &session(), Some(Path::new("/home/mrksvt")));
        assert_eq!(a[0], "pkexec", "the password is the desktop's question");
        assert_eq!(a[1], "env", "pkexec keeps few variables: the rest go as env arguments");
        assert!(a.contains(&"HOME=/root".to_string()), "the root run keeps its own folders");
        assert!(!a.iter().any(|v| v.starts_with("HOME=/home/")), "it never writes the user's home as root");
        assert!(a.contains(&"XDG_RUNTIME_DIR=/run/user/1001".to_string()), "no window without the session's runtime directory");
        assert!(a.contains(&"WAYLAND_DISPLAY=bayu-0".to_string()), "no window without the compositor's socket");
        assert_eq!(a[a.len() - 2], EXE, "the program it starts");
        assert_eq!(a[a.len() - 1], "/home/mrksvt", "the folder it opens");
        assert!(!a.iter().any(|v| v == "XAUTHORITY"), "an absent variable is not passed on empty");
    }

    /// A session that knows neither way of drawing still gets a command (pkexec then says why it cannot open a window).
    #[test]
    fn a_bare_session_still_makes_a_command() {
        let a = argv(Path::new(EXE), &Session::default(), None);
        assert_eq!(a.last().map(String::as_str), Some(EXE), "no folder asked: the program stands last");
        assert_eq!(a.len(), 7, "pkexec, env, and the root run's own folders");
    }
}
