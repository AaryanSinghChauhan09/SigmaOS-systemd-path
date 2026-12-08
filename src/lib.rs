#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-systemd-path: systemd .path unit management.
//!
//! - `.path` unit parser: [Path] PathExists=, PathExistsGlob=,
//!   PathChanged=, PathModified=, DirectoryNotEmpty=,
//!   DirectoryNotEmptyGlob=, MakeDirectory=, Unit=, TriggerLimit*.
//! - Condition evaluation against the live filesystem:
//!   exists/glob-match/changed-since(mtime)/directory-not-empty.
//! - systemctl backend: `list-units --type=path`.
//!
//! Env: `SIGMAOS_SYSTEMCTL`, `SIGMAOS_PATH_DIRS`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn systemctl_bin() -> String {
    std::env::var("SIGMAOS_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into())
}

fn path_dirs() -> Vec<PathBuf> {
    if let Ok(v) = std::env::var("SIGMAOS_PATH_DIRS") {
        return v.split(':').map(PathBuf::from).collect();
    }
    [
        "/etc/systemd/system",
        "/run/systemd/system",
        "/usr/lib/systemd/system",
        "/lib/systemd/system",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// Trigger condition kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchKind {
    /// PathExists= — fires when path appears.
    Exists,
    /// PathExistsGlob= — glob pattern.
    ExistsGlob,
    /// PathChanged= — fires on mtime/content change.
    Changed,
    /// PathModified= — fires on mtime change (attrib too).
    Modified,
    /// DirectoryNotEmpty= — fires when dir has entries.
    DirNotEmpty,
    /// DirectoryNotEmptyGlob= — glob + non-empty.
    DirNotEmptyGlob,
}

impl WatchKind {
    /// Parse the directive name.
    pub fn from_key(k: &str) -> Option<Self> {
        Some(match k {
            "PathExists" => Self::Exists,
            "PathExistsGlob" => Self::ExistsGlob,
            "PathChanged" => Self::Changed,
            "PathModified" => Self::Modified,
            "DirectoryNotEmpty" => Self::DirNotEmpty,
            "DirectoryNotEmptyGlob" => Self::DirNotEmptyGlob,
            _ => return None,
        })
    }
}

/// A single watch condition.
#[derive(Debug, Clone)]
pub struct Watch {
    /// Condition kind.
    pub kind: WatchKind,
    /// Path or glob pattern.
    pub path: String,
    /// Last-seen mtime for change detection (runtime state).
    pub last_mtime: Option<SystemTime>,
    /// Whether currently triggered.
    pub triggered: bool,
}

/// A parsed .path unit.
#[derive(Debug, Clone, Default)]
pub struct PathUnit {
    /// Unit name (stem).
    pub name: String,
    /// Watch conditions.
    pub watches: Vec<Watch>,
    /// Unit= to activate (default name.service).
    pub unit: Option<String>,
    /// MakeDirectory= — create watched dir if missing.
    pub make_directory: bool,
    /// DirectoryMode= for created dirs.
    pub directory_mode: Option<String>,
    /// TriggerLimitIntervalSec/Burst.
    pub trigger_limit_interval: Option<u64>,
    pub trigger_limit_burst: Option<u32>,
}

impl PathUnit {
    /// The unit activated when triggered.
    pub fn activated_unit(&self) -> String {
        self.unit
            .clone()
            .unwrap_or_else(|| format!("{}.service", self.name.trim_end_matches(".path")))
    }
    /// Whether any condition currently triggers.
    pub fn any_triggered(&self) -> bool {
        self.watches.iter().any(|w| w.triggered)
    }
}

/// Parse a .path unit file.
pub fn parse_path_unit(name: &str, text: &str) -> PathUnit {
    let mut p = PathUnit {
        name: name.to_string(),
        ..Default::default()
    };
    let mut in_path = false;
    // pending continuation: (is_watch, key, accumulated value)
    let mut pending: Option<(bool, String, String)> = None;

    let apply = |p: &mut PathUnit, is_watch: bool, key: &str, val: &str| {
        if is_watch {
            if let Some(kind) = WatchKind::from_key(key) {
                for path in val.split_whitespace() {
                    if !path.is_empty() {
                        p.watches.push(Watch {
                            kind,
                            path: path.to_string(),
                            last_mtime: None,
                            triggered: false,
                        });
                    }
                }
            }
        } else {
            apply_non_watch(p, key, &mut vec![val.to_string()]);
        }
    };

    for raw in text.lines() {
        let line = raw.trim_end();
        let s = line.trim();
        if s.starts_with('[') {
            in_path = s.starts_with("[Path]");
            pending = None;
            continue;
        }
        if !in_path || s.starts_with('#') || s.starts_with(';') || s.is_empty() {
            continue;
        }
        // continuation of previous line ending in \
        if let Some((is_watch, key, acc)) = pending.take() {
            let cont = s.trim_end_matches('\\').trim().to_string();
            let done = !s.ends_with('\\');
            let val = if acc.is_empty() {
                cont
            } else {
                format!("{acc} {cont}")
            };
            if done {
                apply(&mut p, is_watch, &key, &val);
            } else {
                pending = Some((is_watch, key, val));
            }
            continue;
        }
        let Some(eq) = s.find('=') else { continue };
        let k = s[..eq].trim().to_string();
        let mut v = s[eq + 1..].trim().to_string();
        let is_watch = WatchKind::from_key(&k).is_some();
        if v.ends_with('\\') && !v.ends_with("\\\\") {
            v = v.trim_end_matches('\\').trim().to_string();
            pending = Some((is_watch, k, v));
        } else {
            apply(&mut p, is_watch, &k, &v);
        }
    }
    if let Some((is_watch, key, val)) = pending.take() {
        apply(&mut p, is_watch, &key, &val);
    }
    p
}

fn apply_non_watch(p: &mut PathUnit, k: &str, vals: &mut Vec<String>) {
    let v = std::mem::take(vals).join(" ");
    match k {
        "Unit" => p.unit = Some(v),
        "MakeDirectory" => p.make_directory = matches!(v.as_str(), "yes" | "true" | "1"),
        "DirectoryMode" => p.directory_mode = Some(v),
        "TriggerLimitIntervalSec" => p.trigger_limit_interval = v.parse().ok(),
        "TriggerLimitBurst" => p.trigger_limit_burst = v.parse().ok(),
        _ => {}
    }
}

/// Minimal glob match: `*` (any chars), `?` (one char), no `[...]`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_rec(&p, &t)
}

fn glob_rec(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    match p[0] {
        '*' => {
            // collapse consecutive *
            let mut i = 0;
            while i < p.len() && p[i] == '*' {
                i += 1;
            }
            if i == p.len() {
                return true;
            }
            for skip in 0..=t.len() {
                if glob_rec(&p[i..], &t[skip..]) {
                    return true;
                }
            }
            false
        }
        '?' => !t.is_empty() && glob_rec(&p[1..], &t[1..]),
        c => !t.is_empty() && t[0] == c && glob_rec(&p[1..], &t[1..]),
    }
}

/// Evaluate a watch condition against the filesystem.
/// For Changed/Modified: compares current mtime to `last_mtime`
/// (None = first check → triggered if exists).
pub fn eval_watch(w: &Watch) -> io::Result<bool> {
    match w.kind {
        WatchKind::Exists => Ok(Path::new(&w.path).exists()),
        WatchKind::ExistsGlob | WatchKind::DirNotEmptyGlob => {
            // glob: match basename against parent dir entries
            let path = Path::new(&w.path);
            let parent = path.parent().unwrap_or(Path::new("/"));
            let pat = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let rd = match fs::read_dir(parent) {
                Ok(r) => r,
                Err(_) => return Ok(false),
            };
            for e in rd.flatten() {
                if let Some(name) = e.file_name().to_str() {
                    if glob_match(pat, name) {
                        if w.kind == WatchKind::ExistsGlob {
                            return Ok(true);
                        }
                        // DirNotEmptyGlob: dir must be non-empty
                        if e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                            && fs::read_dir(e.path())
                                .map(|mut r| r.next().is_some())
                                .unwrap_or(false)
                        {
                            return Ok(true);
                        }
                    }
                }
            }
            Ok(false)
        }
        WatchKind::DirNotEmpty => {
            let p = Path::new(&w.path);
            if !p.is_dir() {
                return Ok(false);
            }
            Ok(fs::read_dir(p)
                .map(|mut r| r.next().is_some())
                .unwrap_or(false))
        }
        WatchKind::Changed | WatchKind::Modified => {
            let p = Path::new(&w.path);
            let meta = match fs::metadata(p) {
                Ok(m) => m,
                Err(_) => return Ok(false),
            };
            let mtime = meta.modified().ok();
            match (w.last_mtime, mtime) {
                (None, Some(_)) => Ok(true), // first sight → trigger
                (Some(old), Some(new)) => Ok(new > old),
                _ => Ok(false),
            }
        }
    }
}

/// Evaluate all watches in a unit, updating state.
pub fn eval_unit(p: &mut PathUnit) -> io::Result<bool> {
    let mut any = false;
    for w in &mut p.watches {
        let fired = eval_watch(w)?;
        // record mtime for change detection
        if matches!(w.kind, WatchKind::Changed | WatchKind::Modified) {
            w.last_mtime = fs::metadata(&w.path).and_then(|m| m.modified()).ok();
        }
        w.triggered = fired;
        any |= fired;
    }
    Ok(any)
}

/// Find .path unit file by name across dirs.
pub fn find_path_file(name: &str) -> Option<PathBuf> {
    let fname = if name.ends_with(".path") {
        name.to_string()
    } else {
        format!("{name}.path")
    };
    for dir in path_dirs() {
        let p = dir.join(&fname);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Load a .path unit.
pub fn load_path_unit(name_or_path: &str) -> io::Result<PathUnit> {
    let text = if Path::new(name_or_path).exists() {
        fs::read_to_string(name_or_path)?
    } else {
        let p = find_path_file(name_or_path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("path unit {name_or_path} not found"),
            )
        })?;
        fs::read_to_string(p)?
    };
    let stem = Path::new(name_or_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name_or_path)
        .trim_end_matches(".path")
        .to_string();
    Ok(parse_path_unit(&stem, &text))
}

/// All .path units in path dirs.
pub fn all_path_units() -> Vec<(String, PathUnit)> {
    let mut out = Vec::new();
    for dir in path_dirs() {
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) == Some("path") {
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();
                    if let Ok(u) = load_path_unit(&p.to_string_lossy()) {
                        out.push((stem, u));
                    }
                }
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    out.retain(|(n, _)| seen.insert(n.clone()));
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `systemctl list-units --type=path` rows.
pub fn list_path_units_live() -> io::Result<Vec<(String, String, String)>> {
    let out = Command::new(systemctl_bin())
        .args([
            "list-units",
            "--type=path",
            "--all",
            "--no-pager",
            "--no-legend",
            "--plain",
        ])
        .output()?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let mut v = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let t = line.trim().trim_start_matches('●').trim_start();
        let parts: Vec<&str> = t.split_whitespace().collect();
        if parts.len() >= 4 {
            v.push((
                parts[0].to_string(),
                parts[2].to_string(),
                parts[3..].join(" "),
            ));
        }
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_unit() {
        let text = "[Unit]\nDescription=x\n[Path]\nPathExists=/tmp/foo\nPathChanged=/etc/motd\nDirectoryNotEmpty=/var/spool\nUnit=bar.service\nMakeDirectory=yes\n";
        let p = parse_path_unit("test.path", text);
        assert_eq!(p.watches.len(), 3);
        assert_eq!(p.watches[0].kind, WatchKind::Exists);
        assert_eq!(p.watches[1].kind, WatchKind::Changed);
        assert_eq!(p.watches[2].kind, WatchKind::DirNotEmpty);
        assert_eq!(p.activated_unit(), "bar.service");
        assert!(p.make_directory);
    }

    #[test]
    fn default_unit() {
        let p = parse_path_unit("cups.path", "[Path]\nPathExists=/run/cupsd\n");
        assert_eq!(p.activated_unit(), "cups.service");
    }

    #[test]
    fn glob() {
        assert!(glob_match("*.conf", "foo.conf"));
        assert!(glob_match("/etc/*.d/x", "/etc/foo.d/x"));
        assert!(!glob_match("*.conf", "foo.txt"));
        assert!(glob_match("a?c", "abc"));
    }

    #[test]
    fn eval_exists() {
        let w = Watch {
            kind: WatchKind::Exists,
            path: "/etc/hostname".into(),
            last_mtime: None,
            triggered: false,
        };
        assert!(eval_watch(&w).unwrap());
        let w2 = Watch {
            kind: WatchKind::Exists,
            path: "/nonexistent-xyz".into(),
            last_mtime: None,
            triggered: false,
        };
        assert!(!eval_watch(&w2).unwrap());
    }

    #[test]
    fn eval_dir_not_empty() {
        let dir = std::env::temp_dir().join(format!("path-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let w = Watch {
            kind: WatchKind::DirNotEmpty,
            path: dir.to_string_lossy().to_string(),
            last_mtime: None,
            triggered: false,
        };
        assert!(!eval_watch(&w).unwrap()); // empty
        std::fs::write(dir.join("f"), "x").unwrap();
        assert!(eval_watch(&w).unwrap()); // now non-empty
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_units() {
        if Command::new("systemctl").arg("--version").output().is_err() {
            return;
        }
        let units = all_path_units();
        eprintln!("{} .path unit files", units.len());
        let live = list_path_units_live().unwrap();
        eprintln!("{} live path units", live.len());
        for (n, u) in units.iter().take(5) {
            eprintln!(
                "  {n}: {} watches → {}",
                u.watches.len(),
                u.activated_unit()
            );
        }
    }
}
