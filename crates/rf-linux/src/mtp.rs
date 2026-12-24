//! Phones on Linux: MTP devices mounted by Bayu's own mount daemon (`bayu-mountd`, the D-Bus service `org.bayu.Mounts1`).
//!
//! The daemon does the hard part: it finds the phone over libmtp, mounts it through FUSE at `$XDG_RUNTIME_DIR/mounts/<name>`
//! and answers `Mounts` with what it has. The daemon is Bayu's; a desktop without it simply has no phones here (the call fails and
//! nothing is listed), never an error on the page.
//!
//! The list is spoken over D-Bus with `gdbus`, the way `platform::notifications` removes a notification: no D-Bus crate, and a
//! failed call only means no phones. A mount's `path` is an ordinary folder (FUSE), so the rest of the program browses it like any
//! other: the rows of a phone are listed from the folder, not from libmtp.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use super::stubs::shellfolder::ShellChild;

/// What one `Mounts` entry says (the fields the menu uses; the rest of the answer is ignored).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mounted {
    /// The name it shows (the phone's model, e.g. "moto g57 power").
    pub name: String,
    /// Where it is mounted: an ordinary folder through FUSE.
    pub path: PathBuf,
    /// `mtp` for a phone (the daemon also mounts network places, which are not listed here).
    pub kind: String,
}

/// The daemon's `Mounts` answer, read from `gdbus call`'s text.
///
/// The answer is a list of `a{sv}` written by gdbus as `([{'device': <true>, 'icon': <'phone'>, 'id': <'mtp://…'>, 'kind': <'mtp'>,
/// 'name': <'moto g57 power'>, 'path': <'/run/user/1001/mounts/moto g57 power'>, …}],)`. Only the fields wanted are read; the text
/// is a machine's own, not a person's.
pub fn parse_mounts(text: &str) -> Vec<Mounted> {
    let mut out = Vec::new();
    for entry in text.split('{').skip(1) {
        let Some(body) = entry.split('}').next() else { continue };
        let field = |k: &str| -> Option<String> {
            let at = body.find(&format!("'{k}':"))? + k.len() + 4;
            let rest = body[at..].trim_start();
            let rest = rest.strip_prefix('<')?;
            let end = rest.find('>')?;
            let value = &rest[..end];
            let value = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')).unwrap_or(value);
            Some(value.to_string())
        };
        let (Some(name), Some(path)) = (field("name"), field("path")) else { continue };
        if path.is_empty() || // (a place without a folder cannot be browsed here)
            field("kind").is_some_and(|k| k != "mtp")
        {
            continue;
        }
        out.push(Mounted { name, path: PathBuf::from(path), kind: "mtp".into() });
    }
    out
}

/// Whether the daemon is there to ask: its binary is the daemon's own (`gdbus` is the tool used to ask).
fn daemon_installed() -> bool {
    Path::new("/usr/libexec/bayu-mountd").is_file()
}

/// The phones now: one call to the daemon, on the caller's own thread (the places' device look runs in the background).
pub fn mounts() -> Vec<Mounted> {
    if !daemon_installed() {
        return Vec::new();
    }
    let out = Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.bayu.Mounts1", "--object-path", "/org/bayu/Mounts1", "--method", "org.bayu.Mounts1.Mounts"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => parse_mounts(&String::from_utf8_lossy(&o.stdout)),
        _ => Vec::new(),
    }
}

/// The phones as the shell's devices (the sidebar's "Cihazlar" and Home's device cards): `parsing` is the phone's name, which is
/// what every call back into `shellfolder` takes here; the folder itself is the mount's path.
pub fn devices() -> Vec<ShellChild> {
    mounts()
        .into_iter()
        .map(|m| ShellChild {
            name: m.name,
            parsing: format!("bayu-mtp://{}", m.path.display()),
            is_folder: true,
            fs_path: Some(m.path),
            size: None,
            modified_ms: None,
            created_ms: None,
        })
        .collect()
}

/// The folder a parsing name stands for: `bayu-mtp://<folder>`, if it is one of ours.
pub fn path_of(parsing: &str) -> Option<PathBuf> {
    parsing.strip_prefix("bayu-mtp://").filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// The parsing name of a mount's folder.
pub fn parsing_of(path: &Path) -> String {
    format!("bayu-mtp://{}", path.display())
}

/// The name of a mount's folder (the phone's name as the daemon's answer gave it), for the shell's `display_name`.
pub fn name_of(parsing: &str) -> Option<String> {
    let path = path_of(parsing)?;
    match mounts().into_iter().find(|m| m.path == path) {
        Some(m) => Some(m.name),
        None => path.file_name().map(|n| n.to_string_lossy().into_owned()),
    }
}

/// Lists a phone's folder (and its sub-folders) from disk: entries with size and times, in the order the daemon's FUSE gives.
pub fn list(parsing: &str, cancel: &dyn Fn() -> bool, on_batch: &mut dyn FnMut(Vec<ShellChild>)) -> anyhow::Result<usize> {
    let path = path_of(parsing).ok_or_else(|| anyhow::anyhow!("not a phone folder"))?;
    let mut children = Vec::new();
    for entry in std::fs::read_dir(&path)? {
        if cancel() {
            break;
        }
        let entry = entry?;
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let ms = |t: std::io::Result<std::time::SystemTime>| {
            t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64)
        };
        children.push(ShellChild {
            name,
            parsing: parsing_of(&entry.path()),
            is_folder: meta.is_dir(),
            fs_path: Some(entry.path()),
            size: if meta.is_dir() { None } else { Some(meta.len()) },
            modified_ms: ms(meta.modified()),
            created_ms: ms(meta.created()),
        });
    }
    let n = children.len();
    on_batch(children);
    Ok(n)
}

/// A phone seen once is kept for the menu and the trail by its parsing name (`bayu-mtp://…`): the lookup for `parent`,
/// `browsable` and `display_name` reads the mounts again, which is one D-Bus call.
static LAST: OnceLock<parking_lot::Mutex<Vec<Mounted>>> = OnceLock::new();

fn remember(m: Vec<Mounted>) -> Vec<Mounted> {
    *LAST.get_or_init(|| parking_lot::Mutex::new(Vec::new())).lock() = m.clone();
    m
}

/// A parsing name of ours that stands for a mount it still has (`browsable`), with the phone's own name.
pub fn place(parsing: &str) -> Option<super::stubs::shellfolder::Place> {
    let path = path_of(parsing)?;
    let mounts = mounts();
    let m = mounts.iter().find(|m| m.path == path)?;
    Some(super::stubs::shellfolder::Place { parsing: parsing.to_string(), name: m.name.clone(), fs_path: Some(m.path.clone()) })
}

/// The place above a phone's folder, up to the phone itself: `parent("bayu-mtp://<folder>/DCIM")` is the phone's folder.
pub fn parent(parsing: &str) -> Option<super::stubs::shellfolder::Place> {
    let path = path_of(parsing)?;
    let up = path.parent()?;
    if up == path {
        return None;
    }
    // (above the phone's own folder is This PC, which the callers stop at)
    let mounts = remember(mounts());
    if let Some(m) = mounts.iter().find(|m| m.path == path) {
        let _ = m;
        return None;
    }
    // a folder inside a mount: back towards the mount's folder
    let root = mounts.iter().filter(|m| up.starts_with(&m.path)).max_by_key(|m| m.path.as_os_str().len())?;
    let inside = up.strip_prefix(&root.path).ok()?;
    Some(super::stubs::shellfolder::Place {
        parsing: parsing_of(up),
        name: if inside.as_os_str().is_empty() { root.name.clone() } else { up.file_name()?.to_string_lossy().into_owned() },
        fs_path: Some(up.to_path_buf()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon's answer as `gdbus call` prints it (a real one, from the moto g57 power on this desk).
    const ANSWER: &str = "([{'device': <true>, 'icon': <'phone'>, 'id': <'mtp://motorola_moto_g57_power_ZP2222SQLL'>, 'kind': <'mtp'>, \
        'name': <'moto g57 power'>, 'network': <false>, 'path': <'/run/user/1001/mounts/moto g57 power'>, \
        'url': <'mtp://motorola_moto_g57_power_ZP2222SQLL'>}],)";

    #[test]
    fn the_daemons_answer_gives_a_phone_and_where_it_is_mounted() {
        let m = parse_mounts(ANSWER);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, "moto g57 power");
        assert_eq!(m[0].path, PathBuf::from("/run/user/1001/mounts/moto g57 power"));
    }

    #[test]
    fn a_network_mount_of_the_daemon_is_not_a_phone() {
        let net = "([{'kind': <'smb'>, 'name': <'share'>, 'path': <'/run/user/1001/mounts/share'>}],)";
        assert!(parse_mounts(net).is_empty());
    }

    #[test]
    fn a_parsing_name_round_trips_through_the_folder() {
        let p = "/run/user/1001/mounts/moto g57 power";
        assert_eq!(path_of(&parsing_of(Path::new(p))), Some(PathBuf::from(p)));
        assert_eq!(path_of("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\USB"), None);
    }
}
