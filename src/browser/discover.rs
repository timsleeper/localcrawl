//! Chromium-family browser auto-discovery. Never downloads anything.

use std::env;
use std::path::{Path, PathBuf};

/// Standard install locations for the current platform, in priority order.
pub fn platform_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        for app in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ] {
            out.push(PathBuf::from(app));
        }
    } else if cfg!(windows) {
        for p in [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ] {
            out.push(PathBuf::from(p));
        }
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            out.push(
                PathBuf::from(local)
                    .join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
            );
        }
    } else {
        for p in [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
        ] {
            out.push(PathBuf::from(p));
        }
    }
    out
}

/// Executable names searched on `PATH`.
pub fn path_names() -> Vec<String> {
    let names = [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "chrome",
    ];
    names
        .iter()
        .map(|n| {
            if cfg!(windows) {
                format!("{n}.exe")
            } else {
                (*n).to_string()
            }
        })
        .collect()
}

fn search_path(names: &[String]) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        for n in names {
            let candidate = dir.join(n);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Finds a browser: explicit path (e.g. `LOCALCRAWL_CHROME_PATH`) if it
/// exists, then standard install paths, then `PATH`.
/// Whether `path` names a Windows program (`.exe`). Off Windows, such a
/// browser cannot be driven: under WSL it runs on the Windows side, which
/// cannot use the Linux profile directory or be stopped with the WSL process.
pub fn is_windows_program(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

pub fn find_browser(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit
        && p.is_file()
    {
        return Some(p.to_path_buf());
    }
    platform_candidates()
        .into_iter()
        .find(|p| p.is_file())
        .or_else(|| search_path(&path_names()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(windows))]
    fn windows_programs_are_recognized() {
        let exe = Path::new("/mnt/c/Program Files/Google/Chrome/Application/chrome.exe");
        assert!(is_windows_program(exe));
        assert!(is_windows_program(Path::new("/mnt/c/x/MSEDGE.EXE")));
        assert!(!is_windows_program(Path::new("/usr/bin/chromium")));
        assert!(!is_windows_program(Path::new("/opt/exe/chrome")));
    }

    #[test]
    fn explicit_path_must_exist() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(find_browser(Some(&exe)), Some(exe.clone()));
        // A missing explicit path falls through to normal discovery.
        let missing = PathBuf::from("/definitely/not/here/chrome");
        assert_ne!(find_browser(Some(&missing)), Some(missing));
    }

    #[test]
    fn candidates_are_absolute() {
        for c in platform_candidates() {
            assert!(c.is_absolute(), "{c:?}");
        }
        assert!(!path_names().is_empty());
    }
}
