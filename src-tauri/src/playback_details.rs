//! What "Copy playback details" says about the computer. People paste it into
//! public bug reports, so nothing here may identify them: no user or host
//! names, no paths, no serial numbers.

#[cfg(target_os = "linux")]
use std::fs;

#[tauri::command]
pub async fn get_system_details() -> Vec<(String, String)> {
    let mut lines: Vec<(&str, String)> = vec![
        ("App", format!("{} ({})", env!("CARGO_PKG_VERSION"), package())),
        (
            "Web engine",
            format!(
                "{} {}",
                if cfg!(windows) {
                    "WebView2"
                } else if cfg!(target_os = "macos") {
                    "WebKit"
                } else {
                    "WebKitGTK"
                },
                tauri::webview_version().unwrap_or_else(|_| "unknown".into())
            ),
        ),
    ];
    lines.extend(platform());
    if let Ok(threads) = std::thread::available_parallelism() {
        lines.push(("CPU threads", threads.to_string()));
    }
    lines.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn package() -> &'static str {
    if cfg!(debug_assertions) {
        "development build"
    } else if crate::flatpak::is_flatpak() {
        "Flatpak"
    } else if cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_some() {
        "AppImage"
    } else if cfg!(target_os = "linux") {
        "other Linux build"
    } else {
        "installed"
    }
}

#[cfg(windows)]
fn platform() -> Vec<(&'static str, String)> {
    vec![("System", format!("Windows, {}", std::env::consts::ARCH))]
}

#[cfg(target_os = "macos")]
fn platform() -> Vec<(&'static str, String)> {
    let version = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    vec![("System", format!("macOS {version}, {}", std::env::consts::ARCH))]
}

#[cfg(target_os = "linux")]
fn platform() -> Vec<(&'static str, String)> {
    let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
    // Inside a Flatpak, /etc/os-release describes the runtime.
    let host = read("/run/host/os-release");
    let os_release = if host.is_empty() { read("/etc/os-release") } else { host };
    let unknown = || "unknown".to_string();

    let mut lines = vec![
        ("GStreamer", gstreamer_version().unwrap_or_else(unknown)),
        ("System", os_name(&os_release).unwrap_or_else(unknown)),
        (
            "Desktop",
            format!(
                "{}, {}",
                std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| unknown()),
                std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| unknown())
            ),
        ),
        ("Graphics", graphics_cards().join(", ")),
    ];
    if let Some(cpu) = cpu_name(&read("/proc/cpuinfo")) {
        lines.push(("CPU", cpu));
    }
    if let Some(memory) = memory(&read("/proc/meminfo")) {
        lines.push(("Memory", memory));
    }
    lines
}

/// The version WebKitGTK uses. It links GStreamer, so the library is already
/// loaded here and needs no dependency of our own.
#[cfg(target_os = "linux")]
fn gstreamer_version() -> Option<String> {
    type GstVersion = unsafe extern "C" fn(*mut u32, *mut u32, *mut u32, *mut u32);
    let (mut major, mut minor, mut micro, mut nano) = (0, 0, 0, 0);
    // SAFETY: gst_version has had this signature since GStreamer 0.10, only
    // writes the four numbers, and may be called before gst_init.
    unsafe {
        let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"gst_version".as_ptr());
        if symbol.is_null() {
            return None;
        }
        let gst_version: GstVersion = std::mem::transmute(symbol);
        gst_version(&mut major, &mut minor, &mut micro, &mut nano);
    }
    Some(format!("{major}.{minor}.{micro}"))
}

#[cfg(target_os = "linux")]
fn graphics_cards() -> Vec<String> {
    let mut cards: Vec<String> = fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            // card0, not its outputs such as card0-DP-1.
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("card"))
                .is_some_and(|n| n.parse::<u32>().is_ok())
        })
        .filter_map(|e| card(&fs::read_to_string(e.path().join("device/uevent")).ok()?))
        .collect();
    cards.sort();
    if let Some(version) = fs::read_to_string("/proc/driver/nvidia/version")
        .ok()
        .and_then(|v| nvidia_version(&v))
    {
        cards.push(format!("NVIDIA driver {version}"));
    }
    if cards.is_empty() {
        cards.push("unknown".into());
    }
    cards
}

#[cfg(target_os = "linux")]
fn card(uevent: &str) -> Option<String> {
    let value = |key: &str| uevent.lines().find_map(|l| l.strip_prefix(key));
    let id = value("PCI_ID=").unwrap_or("no PCI ID");
    Some(format!("{} {id}", value("DRIVER=")?))
}

/// The first number like `595.58.03` in NVIDIA's description of its driver.
#[cfg(target_os = "linux")]
fn nvidia_version(text: &str) -> Option<String> {
    text.lines()
        .next()?
        .split_whitespace()
        .find(|w| w.contains('.') && w.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .map(str::to_string)
}

#[cfg(target_os = "linux")]
fn os_name(os_release: &str) -> Option<String> {
    let name = os_release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))?
        .trim_matches('"');
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(target_os = "linux")]
fn cpu_name(cpuinfo: &str) -> Option<String> {
    let line = cpuinfo.lines().find(|l| l.starts_with("model name"))?;
    Some(line.split_once(':')?.1.trim().to_string())
}

#[cfg(target_os = "linux")]
fn memory(meminfo: &str) -> Option<String> {
    let gib = |key: &str| {
        let line = meminfo.lines().find_map(|l| l.strip_prefix(key))?;
        let kib: f64 = line.trim_start_matches(':').split_whitespace().next()?.parse().ok()?;
        Some(kib / 1024.0 / 1024.0)
    };
    Some(format!(
        "{:.1} GiB, {:.1} available, {:.1} of swap used",
        gib("MemTotal")?,
        gib("MemAvailable")?,
        gib("SwapTotal")? - gib("SwapFree")?
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn reads_the_system_files() {
        assert_eq!(
            card("DRIVER=i915\nPCI_CLASS=30000\nPCI_ID=8086:9B41\n").as_deref(),
            Some("i915 8086:9B41")
        );
        assert_eq!(card("OF_NAME=gpu\n"), None);
        assert_eq!(
            nvidia_version("NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  595.58.03  Release Build\nGCC version: 14.2.1\n").as_deref(),
            Some("595.58.03")
        );
        assert_eq!(
            os_name("NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.5 LTS\"\n").as_deref(),
            Some("Ubuntu 24.04.5 LTS")
        );
        assert_eq!(
            cpu_name("processor\t: 0\nmodel name\t: Intel(R) Core(TM) i5-10210U\n").as_deref(),
            Some("Intel(R) Core(TM) i5-10210U")
        );
        assert_eq!(
            memory("MemTotal:        7549747 kB\nMemAvailable:    1887437 kB\nSwapTotal:      16777216 kB\nSwapFree:       13107200 kB\n").as_deref(),
            Some("7.2 GiB, 1.8 available, 3.5 of swap used")
        );
    }
}
