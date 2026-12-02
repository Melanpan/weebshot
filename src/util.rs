use std::path::{Path, PathBuf};

/// `83.456` -> `00:01:23.456`
pub fn fmt_time(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// Short form for ruler labels: `1:23`, `1:02:03`, or `1:23.5` when `fine`.
pub fn fmt_ruler(t: f64, fine: bool) -> String {
    let t = t.max(0.0);
    let whole = t.floor() as u64;
    let (h, m, s) = (whole / 3600, whole / 60 % 60, whole % 60);
    let base = if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    };
    if fine {
        format!("{base}.{:02}", ((t.fract() * 100.0).round() as u64).min(99))
    } else {
        base
    }
}

/// SMPTE-style timecode `HH:MM:SS:FF` for a frame rate.
pub fn fmt_timecode(t: f64, fps: f64) -> String {
    let fps_round = fps.round().max(1.0) as u64;
    let frame = frame_at(t, fps);
    let secs = frame / fps_round;
    format!(
        "{:02}:{:02}:{:02}:{:02}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60,
        frame % fps_round
    )
}

pub fn frame_at(t: f64, fps: f64) -> u64 {
    (t.max(0.0) * fps).round() as u64
}

/// Parse a user-typed position: `83.5`, `1:23.5`, `1:02:03.250`, `00:01:23:12`
/// (timecode with frames, when `fps` is known) or `#2000` / `f2000` (frame number).
pub fn parse_position(s: &str, fps: f64) -> Option<f64> {
    let s = s.trim();
    if let Some(frame) = s.strip_prefix('#').or_else(|| s.strip_prefix(['f', 'F'])) {
        let n: f64 = frame.trim().parse().ok()?;
        return (fps > 0.0).then(|| n / fps);
    }
    let parts: Vec<&str> = s.split(':').collect();
    let num = |p: &str| p.trim().parse::<f64>().ok().filter(|v| *v >= 0.0);
    match parts.as_slice() {
        [sec] => num(sec),
        [m, sec] => Some(num(m)? * 60.0 + num(sec)?),
        [h, m, sec] => Some(num(h)? * 3600.0 + num(m)? * 60.0 + num(sec)?),
        [h, m, sec, f] if fps > 0.0 => Some(
            ((num(h)? * 3600.0 + num(m)? * 60.0 + num(sec)?) * fps.round().max(1.0) + num(f)?)
                / fps,
        ),
        _ => None,
    }
}

/// Filename-safe timestamp: `83.456` -> `01m23s456`, `3723.5` -> `1h02m03s500`
pub fn time_tag(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    let (h, m, s, frac) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    if h > 0 {
        format!("{h}h{m:02}m{s:02}s{frac:03}")
    } else {
        format!("{m:02}m{s:02}s{frac:03}")
    }
}

/// Expand a filename template. Unknown `{tokens}` are left as-is; characters
/// Windows doesn't allow in filenames are replaced.
pub fn expand_template(template: &str, vars: &[(&str, String)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out.chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// `dir/stem.ext`, or `dir/stem (2).ext` etc. if that already exists.
pub fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    unique_path_avoiding(dir, stem, ext, |_| false)
}

/// Pick a free output name, including paths reserved by pending jobs.
pub fn unique_path_avoiding(
    dir: &Path,
    stem: &str,
    ext: &str,
    reserved: impl Fn(&Path) -> bool,
) -> PathBuf {
    // An empty extension names a folder (PNG frames).
    let dot = if ext.is_empty() { "" } else { "." };
    std::iter::once(dir.join(format!("{stem}{dot}{ext}")))
        .chain((2..).map(|n| dir.join(format!("{stem} ({n}){dot}{ext}"))))
        .find(|path| !reserved(path) && !path.exists())
        .unwrap()
}

/// Open a folder in the system file manager, selecting `file` if given.
pub fn reveal(dir: &Path, file: Option<&Path>) {
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("explorer");
        match file {
            Some(f) => cmd.arg(format!("/select,{}", f.display())),
            None => cmd.arg(dir),
        };
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = std::process::Command::new(opener).arg(dir).spawn();
    }
}

/// The user's Pictures folder (falling back to their home folder), for results of pasted images.
pub fn pictures_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(find_pictures_dir).clone()
}

fn find_pictures_dir() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    // On Linux the folder can be renamed (or translated); xdg-user-dirs knows where it is.
    #[cfg(target_os = "linux")]
    if let Ok(out) = std::process::Command::new("xdg-user-dir")
        .arg("PICTURES")
        .output()
        && out.status.success()
    {
        let dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        if dir.is_dir() && dir != home {
            return dir;
        }
    }
    Some(home.join("Pictures"))
        .filter(|dir| dir.is_dir())
        .unwrap_or(home)
}

pub fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.2} MB", b / 1024.0 / 1024.0)
    } else {
        format!("{:.0} KB", b / 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_path_skips_pending_outputs() {
        let dir = Path::new("weebshot-test-directory");
        let reserved = dir.join("queued.mp4");
        let output = unique_path_avoiding(dir, "queued", "mp4", |path| path == reserved);
        assert_eq!(output, dir.join("queued (2).mp4"));
        let folder = dir.join("frames");
        let output = unique_path_avoiding(dir, "frames", "", |path| path == folder);
        assert_eq!(output, dir.join("frames (2)"));
    }

    #[test]
    fn formats_times() {
        assert_eq!(fmt_time(83.456), "00:01:23.456");
        assert_eq!(fmt_time(3723.5), "01:02:03.500");
        assert_eq!(time_tag(83.456), "01m23s456");
        assert_eq!(time_tag(3723.5), "1h02m03s500");
        assert_eq!(fmt_ruler(83.456, false), "1:23");
        assert_eq!(fmt_ruler(83.456, true), "1:23.46");
        assert_eq!(fmt_ruler(3723.0, false), "1:02:03");
    }

    #[test]
    fn timecodes() {
        let fps = 24000.0 / 1001.0;
        assert_eq!(frame_at(0.0, fps), 0);
        assert_eq!(frame_at(1001.0 / 24000.0 * 100.0, fps), 100);
        assert_eq!(fmt_timecode(1.5, 24.0), "00:00:01:12");
    }

    #[test]
    fn fractional_timecodes_round_trip_to_the_same_frame() {
        for fps in [24000.0 / 1001.0, 30000.0 / 1001.0, 60000.0 / 1001.0, 24.0] {
            for time in [0.0, 1.5, 3599.99, 3600.0, 7200.25] {
                let parsed = parse_position(&fmt_timecode(time, fps), fps).unwrap();
                assert_eq!(frame_at(parsed, fps), frame_at(time, fps));
            }
        }
    }

    #[test]
    fn parses_positions() {
        assert_eq!(parse_position("83.5", 24.0), Some(83.5));
        assert_eq!(parse_position("1:23.5", 24.0), Some(83.5));
        assert_eq!(parse_position("1:02:03", 24.0), Some(3723.0));
        assert_eq!(parse_position("00:00:01:12", 24.0), Some(1.5));
        assert_eq!(parse_position("#48", 24.0), Some(2.0));
        assert_eq!(parse_position("abc", 24.0), None);
        assert_eq!(parse_position("-3", 24.0), None);
    }

    #[test]
    fn templates() {
        let vars = [
            ("name", "Show - 01".to_string()),
            ("time", "01m23s456".to_string()),
        ];
        assert_eq!(
            expand_template("{name}_{time}", &vars),
            "Show - 01_01m23s456"
        );
        assert_eq!(
            expand_template("{name}: {nope}", &vars),
            "Show - 01_ {nope}"
        );
    }
}
