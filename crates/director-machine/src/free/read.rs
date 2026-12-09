//! Reading each of `free`'s conditions, per OS (see `free`). Each reader says `None` when it
//! can't tell; the outputs are parsed in plain functions, tested on samples.

use serde_json::Value;
use std::time::Duration;

use crate::hardware::command_output;

/// Longest a model server may take to say whether it is serving.
const MODEL_WAIT: Duration = Duration::from_secs(5);

/// The busiest GPU's use in percent, from `nvidia-smi`.
pub(super) async fn gpu_percent() -> Option<u32> {
    let used = command_output(
        "nvidia-smi",
        &[
            "--query-gpu=utilization.gpu",
            "--format=csv,noheader,nounits",
        ],
    )
    .await?;
    gpu_use(&used)
}

/// `nvidia-smi --query-gpu=utilization.gpu --format=csv,noheader,nounits`: the busiest GPU's
/// percent; `None` when no line reads.
fn gpu_use(text: &str) -> Option<u32> {
    text.lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .max()
}

#[cfg(target_os = "macos")]
pub(super) async fn on_power() -> Option<bool> {
    pmset_on_power(&command_output("/usr/bin/pmset", &["-g", "batt"]).await?)
}

/// `pmset -g batt`'s first line: "Now drawing from 'AC Power'" (a desktop Mac says so too).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
fn pmset_on_power(text: &str) -> Option<bool> {
    let source = text.lines().next()?.split('\'').nth(1)?;
    Some(source == "AC Power")
}

#[cfg(target_os = "macos")]
pub(super) async fn idle_for() -> Option<Duration> {
    let listed = command_output("/usr/sbin/ioreg", &["-c", "IOHIDSystem", "-d", "4"]).await?;
    hid_idle(&listed)
}

/// `ioreg -c IOHIDSystem`'s `"HIDIdleTime" = <nanoseconds>`.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
fn hid_idle(text: &str) -> Option<Duration> {
    let (_, after) = text.split_once("\"HIDIdleTime\" = ")?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    Some(Duration::from_nanos(digits.parse().ok()?))
}

#[cfg(target_os = "linux")]
pub(super) async fn on_power() -> Option<bool> {
    let read = |path: std::path::PathBuf| {
        std::fs::read_to_string(path)
            .ok()
            .map(|text| text.trim().to_owned())
    };
    let supplies = std::fs::read_dir("/sys/class/power_supply")
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| {
            let dir = entry.path();
            Supply {
                kind: read(dir.join("type")).unwrap_or_default(),
                online: read(dir.join("online")).map(|online| online == "1"),
                scope: read(dir.join("scope")),
                status: read(dir.join("status")),
            }
        })
        .collect::<Vec<_>>();
    linux_on_power(&supplies)
}

/// A folder in `/sys/class/power_supply`.
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
struct Supply {
    /// `type`: "Mains", "USB", "Battery", ...
    kind: String,
    online: Option<bool>,
    /// "Device" for a mouse's or keyboard's own battery, which doesn't power the computer.
    scope: Option<String>,
    /// A battery's: "Charging", "Discharging", "Full", "Not charging".
    status: Option<String>,
}

/// On power when a mains or USB supply is online; on battery when the computer's own battery is
/// discharging; on power with no battery (a desktop); else unknown.
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
fn linux_on_power(supplies: &[Supply]) -> Option<bool> {
    let external = supplies
        .iter()
        .filter(|supply| matches!(supply.kind.as_str(), "Mains" | "USB"));
    if external.clone().any(|supply| supply.online == Some(true)) {
        return Some(true);
    }
    let batteries: Vec<&Supply> = supplies
        .iter()
        .filter(|supply| supply.kind == "Battery" && supply.scope.as_deref() != Some("Device"))
        .collect();
    if batteries.is_empty() {
        return Some(true);
    }
    if external.clone().any(|supply| supply.online == Some(false))
        || batteries
            .iter()
            .any(|battery| battery.status.as_deref() == Some("Discharging"))
    {
        return Some(false);
    }
    None
}

#[cfg(target_os = "linux")]
pub(super) async fn idle_for() -> Option<Duration> {
    // SAFETY: `getuid` can't fail and touches no memory of ours.
    let uid = unsafe { libc::getuid() }.to_string();
    let shown = command_output(
        "loginctl",
        &["show-user", &uid, "-p", "IdleHint", "-p", "IdleSinceHint"],
    )
    .await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    logind_idle(&shown, now)
}

/// `loginctl show-user`'s `IdleHint` and `IdleSinceHint` (Unix microseconds): how long the user
/// has been idle, or 0 while in use. A session that never set it shows `IdleHint=no` with
/// `IdleSinceHint=0`: unknown.
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
fn logind_idle(text: &str, now: Duration) -> Option<Duration> {
    let value = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
    };
    let since: u64 = value("IdleSinceHint")?.trim().parse().ok()?;
    if since == 0 {
        return None;
    }
    match value("IdleHint")?.trim() {
        "yes" => Some(now.saturating_sub(Duration::from_micros(since))),
        "no" => Some(Duration::ZERO),
        _ => None,
    }
}

#[cfg(windows)]
pub(super) async fn on_power() -> Option<bool> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: a local struct the call fills.
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
        return None;
    }
    windows_on_power(status.ACLineStatus, status.BatteryFlag)
}

/// `SYSTEM_POWER_STATUS`: `ACLineStatus` 1 is on power, 0 on battery, 255 unknown;
/// `BatteryFlag`'s 128 is no battery, which is on power (a desktop).
#[cfg_attr(not(any(test, windows)), allow(dead_code))]
fn windows_on_power(ac_line: u8, battery_flag: u8) -> Option<bool> {
    match ac_line {
        1 => Some(true),
        _ if battery_flag != 255 && battery_flag & 128 != 0 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

#[cfg(windows)]
pub(super) async fn idle_for() -> Option<Duration> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut last = LASTINPUTINFO {
        cbSize: u32::try_from(size_of::<LASTINPUTINFO>()).ok()?,
        dwTime: 0,
    };
    // SAFETY: a local struct whose `cbSize` is its size, as the call requires.
    if unsafe { GetLastInputInfo(&mut last) } == 0 {
        return None;
    }
    // SAFETY: no arguments; it can't fail.
    let now = unsafe { GetTickCount() };
    // Both wrap every 49.7 days, together.
    Some(Duration::from_millis(u64::from(
        now.wrapping_sub(last.dwTime),
    )))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(super) async fn on_power() -> Option<bool> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(super) async fn idle_for() -> Option<Duration> {
    None
}

/// Whether the model server at `root` (its API root, ".../v1") is serving: llama.cpp's
/// `/slots`, else an MLX-style `/health`; `None` when neither says.
///
/// llama.cpp can't tell this link's own requests from anyone else's, so there a model call the
/// server sent through this machine counts as serving too. An MLX-style server that counts its
/// guests apart (the port `director-machine models` offers) is serving only for its host.
pub(super) async fn model_busy(root: &str) -> Option<bool> {
    let http = reqwest::Client::builder()
        .timeout(MODEL_WAIT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let base = model_base(root);
    let get = |path: &str| {
        let request = http.get(format!("{base}{path}"));
        async move {
            let response = request.send().await.ok()?;
            let ok = response.status().is_success();
            let body: Value = serde_json::from_slice(&response.bytes().await.ok()?).ok()?;
            Some((ok, body))
        }
    };
    if let Some((true, slots)) = get("/slots").await
        && let Some(busy) = slots_busy(&slots)
    {
        return Some(busy);
    }
    let (_, health) = get("/health").await?;
    health_busy(&health)
}

/// The server's own root, from its API root: "http://127.0.0.1:8080/v1" is "http://127.0.0.1:8080".
fn model_base(root: &str) -> &str {
    let root = root.trim_end_matches('/');
    root.strip_suffix("/v1").unwrap_or(root)
}

/// llama.cpp's `/slots`: busy when any slot `is_processing` (older builds: `state` not 0).
fn slots_busy(slots: &Value) -> Option<bool> {
    let mut busy = false;
    for slot in slots.as_array()? {
        busy |= match (slot.get("is_processing"), slot.get("state")) {
            (Some(processing), _) => processing.as_bool()?,
            (None, Some(state)) => state.as_u64()? != 0,
            (None, None) => return None,
        };
    }
    Some(busy)
}

/// An MLX-style `/health`: requests `active` and `waiting`, less the guests' among them
/// (`guests.active`, `guests.waiting`). A model not loaded, or loading, serves no one yet (those
/// waiting for it may be this link's own).
fn health_busy(health: &Value) -> Option<bool> {
    if let Some("unloaded" | "unloading" | "loading") = health.get("state").and_then(Value::as_str)
    {
        return Some(false);
    }
    let count = |value: &Value, name: &str| value.get(name).and_then(Value::as_u64);
    let active = count(health, "active")?;
    let waiting = count(health, "waiting").unwrap_or(0);
    let guests = health.get("guests");
    let guest = |name| guests.and_then(|guests| count(guests, name)).unwrap_or(0);
    Some(active.saturating_sub(guest("active")) + waiting.saturating_sub(guest("waiting")) > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn power_reads_per_os() {
        let mac = |source: &str| {
            format!("Now drawing from '{source}'\n -InternalBattery-0 (id=1)\t80%; discharging;\n")
        };
        assert_eq!(pmset_on_power(&mac("AC Power")), Some(true));
        assert_eq!(pmset_on_power(&mac("Battery Power")), Some(false));
        assert_eq!(pmset_on_power(""), None);
        let supply =
            |kind: &str, online: Option<bool>, scope: Option<&str>, status: Option<&str>| Supply {
                kind: kind.to_owned(),
                online,
                scope: scope.map(str::to_owned),
                status: status.map(str::to_owned),
            };
        // A desktop: nothing, or only a wireless mouse's battery.
        assert_eq!(linux_on_power(&[]), Some(true));
        let mouse = supply("Battery", None, Some("Device"), Some("Discharging"));
        assert_eq!(linux_on_power(&[mouse]), Some(true));
        let laptop = |plugged, status| {
            [
                supply("Mains", Some(plugged), None, None),
                supply("Battery", None, Some("System"), Some(status)),
            ]
        };
        assert_eq!(linux_on_power(&laptop(true, "Charging")), Some(true));
        assert_eq!(linux_on_power(&laptop(false, "Discharging")), Some(false));
        let usb_c = [
            supply("USB", Some(true), None, None),
            supply("Battery", None, None, Some("Full")),
        ];
        assert_eq!(linux_on_power(&usb_c), Some(true));
        let unsure = [supply("Battery", None, None, Some("Unknown"))];
        assert_eq!(linux_on_power(&unsure), None);
        assert_eq!(windows_on_power(1, 8), Some(true));
        assert_eq!(windows_on_power(0, 0), Some(false));
        // A desktop: no system battery.
        assert_eq!(windows_on_power(255, 128), Some(true));
        assert_eq!(windows_on_power(255, 255), None);
    }

    #[test]
    fn idle_reads_per_os() {
        let ioreg = "+-o IOHIDSystem  <class IOHIDSystem>\n    | |   \"HIDIdleTime\" = \
                     125000000000\n    | |   \"HIDKeyboard\" = 1\n";
        assert_eq!(hid_idle(ioreg), Some(Duration::from_secs(125)));
        assert_eq!(hid_idle("nothing"), None);
        let now = Duration::from_secs(1_765_000_000);
        let since = (now - Duration::from_secs(20 * 60)).as_micros();
        let idle = format!("IdleHint=yes\nIdleSinceHint={since}\n");
        assert_eq!(logind_idle(&idle, now), Some(Duration::from_secs(20 * 60)));
        let busy = format!("IdleHint=no\nIdleSinceHint={since}\n");
        assert_eq!(logind_idle(&busy, now), Some(Duration::ZERO));
        // No session ever set it.
        assert_eq!(logind_idle("IdleHint=no\nIdleSinceHint=0\n", now), None);
        assert_eq!(logind_idle("", now), None);
    }

    #[test]
    fn gpu_use_is_the_busiest_gpus() {
        assert_eq!(gpu_use("12\n85\n"), Some(85));
        assert_eq!(gpu_use("[N/A]\n"), None);
        assert_eq!(gpu_use(""), None);
    }

    #[test]
    fn a_model_server_says_whether_it_is_serving() {
        assert_eq!(
            model_base("http://127.0.0.1:8081/v1"),
            "http://127.0.0.1:8081"
        );
        assert_eq!(model_base("http://box:8080/v1/"), "http://box:8080");
        assert_eq!(model_base("http://box:11434"), "http://box:11434");
        let slots = |processing: bool| json!([{ "id": 0, "is_processing": false }, { "id": 1, "is_processing": processing }]);
        assert_eq!(slots_busy(&slots(true)), Some(true));
        assert_eq!(slots_busy(&slots(false)), Some(false));
        assert_eq!(slots_busy(&json!([{ "id": 0, "state": 1 }])), Some(true));
        assert_eq!(slots_busy(&json!([{ "id": 0 }])), None);
        assert_eq!(slots_busy(&json!({ "error": "disabled" })), None);
        // Only the guests' requests: not serving its host.
        let health = |active: u64, guests: u64| {
            json!({ "status": "ok", "state": "ready", "active": active, "waiting": 0,
                    "guests": { "active": guests, "waiting": 0 } })
        };
        assert_eq!(health_busy(&health(2, 2)), Some(false));
        assert_eq!(health_busy(&health(3, 2)), Some(true));
        assert_eq!(
            health_busy(&json!({ "state": "unloaded", "waiting": 0 })),
            Some(false)
        );
        // llama.cpp's own `/health` says nothing of its load.
        assert_eq!(health_busy(&json!({ "status": "ok" })), None);
    }
}
