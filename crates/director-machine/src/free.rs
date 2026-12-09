//! Whether this machine is free to take queued work, by rules set at this computer
//! (`director-machine free`, `FreeRules`). A machine with no rules is always free. Each rule's
//! condition is read here, per OS; one that can't be read counts as not met, its reason saying
//! so.
//!
//! - **On power:** macOS `pmset -g batt`; Linux `/sys/class/power_supply` (no battery is on
//!   power); Windows `GetSystemPowerStatus`.
//! - **Idle:** macOS `ioreg`'s `HIDIdleTime`; Windows `GetLastInputInfo`, which sees the session
//!   the program runs in; Linux logind's `IdleHint` for this program's user, which only a desktop
//!   session sets, so it is unknown elsewhere.
//! - **GPU below:** `nvidia-smi`'s use, the highest of the GPUs.
//! - **Model idle:** the model server offered here: llama.cpp's `/slots`, else an MLX-style
//!   `/health` (`model_busy`).

use crate::config::{Config, config_path, load, save};
use crate::{USAGE, runtime};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::watch;

mod read;

/// `director-machine free`'s rules, in `machine.json`. All off: always free.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FreeRules {
    /// Only while on mains power.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) on_power: bool,
    /// Only once no one has used the keyboard or mouse for this long.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) idle_minutes: Option<u32>,
    /// Only while every GPU is less busy than this, 1 to 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gpu_below_percent: Option<u8>,
    /// Only while the model server offered here serves no one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) model_idle: bool,
}

fn is_false(on: &bool) -> bool {
    !*on
}

impl FreeRules {
    pub(crate) fn is_always(&self) -> bool {
        *self == Self::default()
    }

    /// For `free`: "on power, idle 15 min, GPU below 10%, model idle", or "always".
    pub(crate) fn describe(&self) -> String {
        let mut rules = Vec::new();
        if self.on_power {
            rules.push("on power".to_owned());
        }
        if let Some(minutes) = self.idle_minutes {
            rules.push(format!("idle {minutes} min"));
        }
        if let Some(percent) = self.gpu_below_percent {
            rules.push(format!("GPU below {percent}%"));
        }
        if self.model_idle {
            rules.push("model idle".to_owned());
        }
        if rules.is_empty() {
            "always".to_owned()
        } else {
            rules.join(", ")
        }
    }
}

/// Whether the machine is free now, and why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FreeNow {
    pub(crate) free: bool,
    /// The reason it isn't: "on battery", "idle time unknown".
    pub(crate) why: Option<String>,
}

/// One rule's condition, read now.
#[derive(Debug)]
enum Check {
    Met,
    Unmet(String),
    /// Couldn't be read: not met.
    Unknown(String),
}

/// Free when every condition is met. Otherwise the first rule known to be unmet is the reason,
/// ahead of any that couldn't be read: "on battery" says more than "idle time unknown".
fn verdict(checks: Vec<Check>) -> FreeNow {
    let unmet = checks.iter().find_map(|check| match check {
        Check::Unmet(why) => Some(why),
        _ => None,
    });
    let unknown = checks.iter().find_map(|check| match check {
        Check::Unknown(why) => Some(why),
        _ => None,
    });
    let why = unmet.or(unknown).cloned();
    FreeNow {
        free: why.is_none(),
        why,
    }
}

/// Reads the conditions `rules` names, only those, and says whether the machine is free.
/// `model_root`: the model server's API root, as `director-machine models` stored it.
pub(crate) async fn check(rules: &FreeRules, model_root: Option<&str>) -> FreeNow {
    let mut checks = Vec::new();
    if rules.on_power {
        checks.push(match read::on_power().await {
            Some(true) => Check::Met,
            Some(false) => Check::Unmet("on battery".to_owned()),
            None => Check::Unknown("power source unknown".to_owned()),
        });
    }
    if let Some(minutes) = rules.idle_minutes {
        checks.push(match read::idle_for().await {
            Some(idle) if idle >= Duration::from_secs(u64::from(minutes) * 60) => Check::Met,
            Some(idle) => Check::Unmet(format!("in use (idle {} min)", idle.as_secs() / 60)),
            None => Check::Unknown("idle time unknown".to_owned()),
        });
    }
    if let Some(below) = rules.gpu_below_percent {
        checks.push(match read::gpu_percent().await {
            Some(percent) if percent < u32::from(below) => Check::Met,
            Some(percent) => Check::Unmet(format!("GPU at {percent}%")),
            None => Check::Unknown("GPU use unknown".to_owned()),
        });
    }
    if rules.model_idle {
        let busy = match model_root {
            Some(root) => read::model_busy(root).await,
            None => None,
        };
        checks.push(match busy {
            Some(false) => Check::Met,
            Some(true) => Check::Unmet("model serving".to_owned()),
            None => Check::Unknown("model server's load unknown".to_owned()),
        });
    }
    verdict(checks)
}

/// How often a running program checks whether it is free.
pub(crate) const CHECK_EVERY: Duration = Duration::from_secs(30);

/// While `run` runs: checks the rules every `every`, as the config at `path` has them then (as
/// `config` had them while it doesn't read), and puts the answer in `now` whenever it or its
/// reason changes. The link tells its server (`FromMachine::Free`).
pub(crate) async fn keep_checking(
    path: PathBuf,
    mut config: Config,
    every: Duration,
    now: watch::Sender<Option<FreeNow>>,
) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Ok(read) = load(&path) {
            config = read;
        }
        let root = config.models.as_ref().map(|models| models.url.as_str());
        let checked = check(&config.free, root).await;
        now.send_if_modified(|current| {
            let changed = current.as_ref() != Some(&checked);
            *current = Some(checked);
            changed
        });
    }
}

/// The longest `--idle`: a day.
const MAX_IDLE_MINUTES: u32 = 24 * 60;

/// `free`'s arguments.
#[derive(Debug, PartialEq)]
pub(crate) enum FreeArgs {
    /// Bare: print the rules and whether the machine is free now.
    Show,
    /// `--always`, or any of the rules' flags: these rules, replacing the ones there were.
    Set(FreeRules),
}

/// `free [--always | [--on-power] [--idle <minutes>] [--gpu-below <percent>] [--model-idle]]`.
pub(crate) fn parse_free(args: &[&str]) -> Result<FreeArgs, String> {
    match args {
        [] => return Ok(FreeArgs::Show),
        ["--always"] => return Ok(FreeArgs::Set(FreeRules::default())),
        _ => {}
    }
    let mut rules = FreeRules::default();
    let mut args = args.iter();
    while let Some(&flag) = args.next() {
        match (flag, args.as_slice().first()) {
            ("--on-power", _) if !rules.on_power => rules.on_power = true,
            ("--model-idle", _) if !rules.model_idle => rules.model_idle = true,
            ("--idle", Some(raw)) if rules.idle_minutes.is_none() => {
                rules.idle_minutes = Some(parse_minutes(raw)?);
                args.next();
            }
            ("--gpu-below", Some(raw)) if rules.gpu_below_percent.is_none() => {
                rules.gpu_below_percent = Some(parse_percent(raw)?);
                args.next();
            }
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(FreeArgs::Set(rules))
}

/// `--idle`'s minutes: "15", "15m" or "2h", 1 minute to a day.
fn parse_minutes(raw: &str) -> Result<u32, String> {
    let (number, scale) = match raw.strip_suffix('h') {
        Some(hours) => (hours, 60),
        None => (raw.strip_suffix('m').unwrap_or(raw), 1),
    };
    number
        .parse::<u32>()
        .ok()
        .and_then(|number| number.checked_mul(scale))
        .filter(|minutes| (1..=MAX_IDLE_MINUTES).contains(minutes))
        .ok_or_else(|| format!("--idle takes 1 minute to a day, such as 15m or 2h, not {raw:?}"))
}

/// `--gpu-below`'s percent: "10" or "10%", 1 to 100.
fn parse_percent(raw: &str) -> Result<u8, String> {
    raw.strip_suffix('%')
        .unwrap_or(raw)
        .parse::<u8>()
        .ok()
        .filter(|percent| (1..=100).contains(percent))
        .ok_or_else(|| format!("--gpu-below takes a percent from 1 to 100, not {raw:?}"))
}

/// `free`: sets the rules, then says what they are and whether the machine is free now.
pub(crate) fn free(args: FreeArgs) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    if let FreeArgs::Set(rules) = args {
        if rules.model_idle && config.models.is_none() {
            return Err(
                "--model-idle asks the model server this machine offers, and it offers none; \
                 run `director-machine models <url>` first"
                    .to_owned(),
            );
        }
        config.free = rules;
        save(&path, &config)?;
        println!("Saved: a running director-machine applies it within 30 seconds.");
    }
    println!("Free when: {}", config.free.describe());
    let root = config.models.as_ref().map(|models| models.url.as_str());
    let now = runtime()?.block_on(check(&config.free, root));
    match now.why {
        None => println!("Now:       free"),
        Some(why) => println!("Now:       not free: {why}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_takes_its_rules_or_always() {
        assert_eq!(parse_free(&[]), Ok(FreeArgs::Show));
        assert_eq!(
            parse_free(&["--always"]),
            Ok(FreeArgs::Set(FreeRules::default()))
        );
        let all = parse_free(&[
            "--on-power",
            "--idle",
            "15m",
            "--gpu-below",
            "10%",
            "--model-idle",
        ]);
        let rules = FreeRules {
            on_power: true,
            idle_minutes: Some(15),
            gpu_below_percent: Some(10),
            model_idle: true,
        };
        assert_eq!(all, Ok(FreeArgs::Set(rules.clone())));
        assert_eq!(
            rules.describe(),
            "on power, idle 15 min, GPU below 10%, model idle"
        );
        assert_eq!(
            parse_free(&["--idle", "2h"]),
            Ok(FreeArgs::Set(FreeRules {
                idle_minutes: Some(120),
                ..FreeRules::default()
            }))
        );
        assert_eq!(parse_minutes("15"), Ok(15));
        for refused in [
            &["--idle"][..],
            &["--on-power", "--on-power"],
            &["--always", "--on-power"],
            &["--gpu"],
        ] {
            assert_eq!(parse_free(refused), Err(USAGE.to_owned()), "{refused:?}");
        }
        for (args, says) in [
            (["--idle", "0"], "1 minute to a day"),
            (["--idle", "25h"], "1 minute to a day"),
            (["--idle", "15s"], "1 minute to a day"),
            (["--gpu-below", "0"], "1 to 100"),
            (["--gpu-below", "101"], "1 to 100"),
        ] {
            let err = parse_free(&args).unwrap_err();
            assert!(err.contains(says), "{args:?}: {err}");
        }
        // The rules are written only when there are some.
        let json = serde_json::to_value(FreeRules {
            on_power: true,
            idle_minutes: Some(15),
            ..FreeRules::default()
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "on_power": true, "idle_minutes": 15 })
        );
        assert!(FreeRules::default().is_always());
    }

    #[test]
    fn a_rule_known_unmet_is_the_reason_before_one_unknown() {
        let unmet = |why: &str| Check::Unmet(why.to_owned());
        let unknown = |why: &str| Check::Unknown(why.to_owned());
        let why = |checks| verdict(checks).why;
        // No rules, or every one met: free.
        assert_eq!(
            verdict(vec![]),
            FreeNow {
                free: true,
                why: None
            }
        );
        assert_eq!(why(vec![Check::Met, Check::Met]), None);
        assert_eq!(
            why(vec![unknown("idle time unknown"), unmet("GPU at 85%")]).as_deref(),
            Some("GPU at 85%")
        );
        assert_eq!(
            why(vec![unmet("on battery"), unmet("GPU at 85%")]).as_deref(),
            Some("on battery")
        );
        // A condition that can't be read is not met.
        let unread = verdict(vec![Check::Met, unknown("idle time unknown")]);
        assert!(!unread.free);
        assert_eq!(unread.why.as_deref(), Some("idle time unknown"));
    }

    /// What `keep_checking` says next, within a time limit.
    async fn next(now: &mut watch::Receiver<Option<FreeNow>>) -> FreeNow {
        tokio::time::timeout(Duration::from_secs(10), now.changed())
            .await
            .expect("an answer within 10 s")
            .unwrap();
        now.borrow_and_update().clone().unwrap()
    }

    /// With rules that read nothing here: no command is run.
    #[tokio::test]
    async fn a_running_program_tells_of_a_change_to_the_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("machine.json");
        let mut config: Config = serde_json::from_str(
            r#"{"server":"http://127.0.0.1:7777","machine_id":3,"token":"t","roots":[]}"#,
        )
        .unwrap();
        save(&path, &config).unwrap();
        let (sender, mut now) = watch::channel(None);
        let every = Duration::from_millis(20);
        let checking = tokio::spawn(keep_checking(path.clone(), config.clone(), every, sender));
        let first = next(&mut now).await;
        assert!(first.free && first.why.is_none());
        config.free.model_idle = true;
        save(&path, &config).unwrap();
        let second = next(&mut now).await;
        assert!(!second.free);
        assert_eq!(second.why.as_deref(), Some("model server's load unknown"));
        // Unchanged, it isn't told again.
        tokio::time::sleep(every * 5).await;
        assert!(!now.has_changed().unwrap());
        checking.abort();
    }

    #[tokio::test]
    async fn no_rules_reads_nothing_and_is_free() {
        let now = tokio::time::timeout(Duration::from_secs(5), check(&FreeRules::default(), None))
            .await
            .unwrap();
        assert!(now.free && now.why.is_none());
        // A model rule with no model server offered can't be read.
        let rules = FreeRules {
            model_idle: true,
            ..FreeRules::default()
        };
        let now = tokio::time::timeout(Duration::from_secs(5), check(&rules, None))
            .await
            .unwrap();
        assert_eq!(now.why.as_deref(), Some("model server's load unknown"));
        assert_eq!(rules.describe(), "model idle");
        assert_eq!(FreeRules::default().describe(), "always");
    }
}
