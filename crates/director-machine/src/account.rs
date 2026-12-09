//! `join`, `lock on` and `lock off`: what is set up against the server's account.

use crate::config::{Config, LockConfig, config_path, load, pinned, save, server_origin};
use crate::share::{join_shares, listed};
use crate::{CALL_TIMEOUT, JsonBody, USAGE, client, error_message, read_capped, runtime};
use director_machine::lock::{self as lock, AccountPasskey, Lock};
use director_machine::protocol::{Join, Joined};
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::time::SystemTime;

/// What this computer is called when `--name` isn't given.
fn default_name() -> String {
    let from_env = ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|var| std::env::var(var).ok());
    let from_file = || {
        std::fs::read_to_string("/etc/hostname")
            .ok()
            .map(|name| name.trim().to_owned())
    };
    from_env
        .or_else(from_file)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "This machine".to_owned())
}

/// `join`'s arguments: `<server> <code> [--name <name>] [--share <folder>]...`.
#[derive(Debug, PartialEq)]
pub(crate) struct JoinArgs<'a> {
    server: &'a str,
    code: &'a str,
    name: Option<&'a str>,
    /// `--share`, as typed, in order: may be given any number of times.
    shares: Vec<&'a str>,
    /// Whether to turn the lock on (`--no-lock` turns it off).
    lock: bool,
}

pub(crate) fn parse_join<'a>(args: &[&'a str]) -> Result<JoinArgs<'a>, String> {
    let [server, code, ref flags @ ..] = *args else {
        return Err(USAGE.to_owned());
    };
    let mut parsed = JoinArgs {
        server,
        code,
        name: None,
        shares: Vec::new(),
        lock: true,
    };
    let mut flags = flags.iter();
    while let Some(&flag) = flags.next() {
        if flag == "--no-lock" && parsed.lock {
            parsed.lock = false;
            continue;
        }
        match (flag, flags.next()) {
            ("--name", Some(&name)) if parsed.name.is_none() => parsed.name = Some(name),
            ("--share", Some(&folder)) => parsed.shares.push(folder),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(parsed)
}

/// `join`: asks what to share (`join_shares`), then trades the code for this machine's token,
/// then turns the lock on unless `--no-lock` (`pin_lock`). A lock that can't be turned on is
/// skipped, saying why.
pub(crate) fn join(args: JoinArgs) -> Result<(), String> {
    let path = config_path()?;
    if path.exists() {
        return Err(format!(
            "this computer has joined a server already ({}); delete that file to join again",
            path.display()
        ));
    }
    let origin = server_origin(args.server)?;
    // Before the code is used: it works once, so a typo here mustn't waste it.
    let roots = join_shares(&args.shares, std::io::stdin().is_terminal())?;
    let input = Join {
        code: args.code.trim().to_owned(),
        name: args.name.map_or_else(default_name, str::to_owned),
        os: std::env::consts::OS.to_owned(),
    };
    let url = format!("{origin}/api/machines/join");
    let joined: Joined = runtime()?.block_on(async {
        let response = client()?
            .post(&url)
            .json_body(&input)
            .timeout(CALL_TIMEOUT)
            .send()
            .await
            .map_err(|err| format!("can't reach {origin}: {err}"))?;
        let status = response.status();
        let body = read_capped(response).await?;
        if !status.is_success() {
            return Err(format!(
                "{origin} refused: {}",
                error_message(status, &body)
            ));
        }
        serde_json::from_slice(&body)
            .map_err(|err| format!("{origin}'s answer isn't a join: {err}"))
    })?;
    let mut config = Config {
        server: origin.clone(),
        machine_id: joined.machine_id,
        token: joined.token,
        roots,
        models: None,
        shell: true,
        lock: None,
        mcp: BTreeMap::new(),
        harnesses: BTreeMap::new(),
        free: crate::free::FreeRules::default(),
    };
    // Saved before anything else can fail: the code is used up, and the token is the machine's.
    save(&path, &config)?;
    println!(
        "Joined {origin} as machine {}, sharing {}.",
        config.machine_id,
        listed(&config.roots)
    );
    if !args.lock {
        println!("No lock (--no-lock). Turn it on later with: director-machine lock on");
    } else {
        match pin_lock(&mut config, lock::DEFAULT_HOURS) {
            Ok(names) => {
                save(&path, &config)?;
                println!("{names}");
            }
            Err(why) => {
                println!("Skipped the lock: {why}. Turn it on later with: director-machine lock on")
            }
        }
    }
    println!("Start it with: director-machine run");
    Ok(())
}

/// `lock on [--hours <1-72>]`: pins the account's passkeys and locks the machine. Run at the
/// computer, where the server is trusted for this moment as it is when joining. Without
/// `--hours`, a lock that is on keeps its hours.
pub(crate) fn lock_on(hours: Option<&str>) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let hours = match hours {
        Some(hours) => parse_hours(hours)?,
        None => config
            .lock
            .as_ref()
            .map_or(lock::DEFAULT_HOURS, |lock| lock.hours),
    };
    let names = pin_lock(&mut config, hours)?;
    save(&path, &config)?;
    println!("{names}");
    println!("A running director-machine locks within 2 seconds.");
    Ok(())
}

/// `lock off`: chats use the machine without unlocking it again.
pub(crate) fn lock_off() -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    if config.lock.take().is_none() {
        println!("The lock is off already.");
        return Ok(());
    }
    save(&path, &config)?;
    println!(
        "The lock is off: chats use this machine without unlocking it. A running \
         director-machine applies it within 2 seconds."
    );
    Ok(())
}

/// Sets `config`'s lock to the passkeys the server lists for this machine's account now, open
/// for `hours` per unlock, once a lock made from them checks out. What to tell the owner: the
/// passkeys pinned, by name, for them to recognize. Not saved.
fn pin_lock(config: &mut Config, hours: u32) -> Result<String, String> {
    let passkeys = account_passkeys(config)?;
    if passkeys.is_empty() {
        return Err("the account has no passkey yet; add one in Settings → Security".to_owned());
    }
    let pinned_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| "this computer's clock is set before 1970".to_owned())?
        .as_millis() as u64;
    // Checked before it's kept: a lock the program can't make would stop it serving.
    Lock::new(&config.server, pinned(&passkeys), hours, pinned_at)?;
    let names: Vec<String> = passkeys
        .iter()
        .map(|pinned| format!("  {} (added {})", pinned.name, pinned.created_at))
        .collect();
    config.lock = Some(LockConfig {
        hours,
        passkeys,
        pinned_at,
    });
    Ok(format!(
        "Locked. Chats can't use this machine until one of these passkeys unlocks it from the \
         web, for {hours} hours at a time. Check they're yours:\n{}",
        names.join("\n")
    ))
}

/// The passkeys of the account `config`'s token belongs to, as the server lists them
/// (`GET /api/machine/passkeys`).
fn account_passkeys(config: &Config) -> Result<Vec<AccountPasskey>, String> {
    let origin = server_origin(&config.server)?;
    let url = format!("{origin}/api/machine/passkeys");
    let mut bearer = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", config.token))
        .map_err(|_| "the token in the config file is malformed".to_owned())?;
    bearer.set_sensitive(true);
    runtime()?.block_on(async {
        let response = client()?
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, bearer)
            .timeout(CALL_TIMEOUT)
            .send()
            .await
            .map_err(|err| format!("can't reach {origin}: {err}"))?;
        let status = response.status();
        let body = read_capped(response).await?;
        if !status.is_success() {
            return Err(format!(
                "{origin} didn't list the account's passkeys: {}",
                error_message(status, &body)
            ));
        }
        serde_json::from_slice(&body)
            .map_err(|err| format!("{origin}'s list of passkeys can't be read: {err}"))
    })
}

/// `--hours`: a whole number from 1 to 72.
fn parse_hours(raw: &str) -> Result<u32, String> {
    match raw.parse::<u32>() {
        Ok(hours) if (1..=lock::MAX_HOURS).contains(&hours) => Ok(hours),
        _ => Err(format!(
            "--hours takes a whole number from 1 to {}, not {raw:?}",
            lock::MAX_HOURS
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_takes_a_name_and_any_number_of_shares() {
        let parsed = parse_join(&[
            "https://d.example",
            "c0de",
            "--share",
            "/a",
            "--name",
            "Laptop",
            "--share",
            "/b",
        ])
        .unwrap();
        assert_eq!(
            parsed,
            JoinArgs {
                server: "https://d.example",
                code: "c0de",
                name: Some("Laptop"),
                shares: vec!["/a", "/b"],
                lock: true,
            }
        );
        assert!(!parse_join(&["s", "c", "--no-lock"]).unwrap().lock);
        assert_eq!(parse_join(&["s", "c"]).unwrap().shares, Vec::<&str>::new());
        for bad in [
            &["s"][..],
            &["s", "c", "--share"],
            &["s", "c", "--name", "a", "--name", "b"],
            &["s", "c", "extra"],
            &["s", "c", "--nope", "x"],
        ] {
            assert!(parse_join(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn hours_are_a_whole_number_from_1_to_72() {
        assert_eq!(parse_hours("1"), Ok(1));
        assert_eq!(parse_hours("72"), Ok(72));
        for bad in ["0", "73", "-1", "12h", "", " 12"] {
            assert!(parse_hours(bad).is_err(), "{bad:?}");
        }
    }
}
