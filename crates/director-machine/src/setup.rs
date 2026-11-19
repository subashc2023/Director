//! `models`, `shell`, `mcp` and `harness`: the commands that set up what a machine offers.

use crate::config::{ModelsConfig, config_path, load, save};
use crate::{USAGE, runtime};
use director_machine::folders::{self};
use director_machine::harness::{self, HarnessConfig, HarnessKind};
use director_machine::mcp_servers::{self, McpConfig};
use director_machine::models::{self};

/// The largest `--window` taken, in tokens: past any model's, so only a slip is refused.
const MAX_WINDOW: u32 = 10_000_000;

/// `models <url> [--window <tokens>]`: offers the model server at `url` to the owner's chats.
pub(crate) fn models(url: &str, window: Option<&str>) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let (url, warning) = models::check_root(url)?;
    let window = window.map(parse_window).transpose()?;
    if let Some(warning) = warning {
        eprintln!("director-machine: warning: {warning}");
    }
    config.models = Some(ModelsConfig {
        url: url.clone(),
        window,
    });
    save(&path, &config)?;
    let stated = window.map_or_else(String::new, |tokens| {
        format!(", with {tokens} tokens of context")
    });
    println!(
        "Offering {url}{stated} to your chats; a running director-machine offers it once restarted."
    );
    Ok(())
}

/// `--window`'s tokens: a whole number from 1 to `MAX_WINDOW`.
fn parse_window(raw: &str) -> Result<u32, String> {
    match raw.parse::<u32>() {
        Ok(tokens) if (1..=MAX_WINDOW).contains(&tokens) => Ok(tokens),
        _ => Err(format!(
            "--window takes a number of tokens from 1 to {MAX_WINDOW}, not {raw:?}"
        )),
    }
}

pub(crate) fn models_off() -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    if config.models.take().is_none() {
        println!("No model server is offered.");
        return Ok(());
    }
    save(&path, &config)?;
    println!(
        "Offering no model server; a running director-machine stops offering it once restarted."
    );
    Ok(())
}

/// `shell on|off`: whether chats may run commands here at all, whatever the server asks.
pub(crate) fn set_shell(on: bool) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let state = if on { "on" } else { "off" };
    if config.shell == on {
        println!("The shell is {state} already.");
        return Ok(());
    }
    config.shell = on;
    save(&path, &config)?;
    let what = if on {
        "chats may run commands here again"
    } else {
        "chats' shell calls are refused here; the file tools still work"
    };
    println!(
        "The shell is {state}: {what}. A running director-machine applies it within 2 seconds."
    );
    Ok(())
}

/// `mcp add`'s arguments: `<name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]`.
#[derive(Debug, PartialEq)]
pub(crate) struct McpAddArgs<'a> {
    name: &'a str,
    /// `--env`, split at its first `=`: may be given any number of times.
    env: Vec<(&'a str, &'a str)>,
    cwd: Option<&'a str>,
    command: &'a str,
    args: Vec<&'a str>,
}

pub(crate) fn parse_mcp_add<'a>(args: &[&'a str]) -> Result<McpAddArgs<'a>, String> {
    let [name, ref rest @ ..] = *args else {
        return Err(USAGE.to_owned());
    };
    let Some(split) = rest.iter().position(|arg| *arg == "--") else {
        return Err(USAGE.to_owned());
    };
    let [command, ref command_args @ ..] = rest[split + 1..] else {
        return Err(USAGE.to_owned());
    };
    let mut parsed = McpAddArgs {
        name,
        env: Vec::new(),
        cwd: None,
        command,
        args: command_args.to_vec(),
    };
    let mut flags = rest[..split].iter();
    while let Some(&flag) = flags.next() {
        match (flag, flags.next()) {
            ("--env", Some(&pair)) => {
                // The value may be a secret: the error doesn't repeat it.
                let (key, value) = pair
                    .split_once('=')
                    .filter(|(key, _)| !key.is_empty())
                    .ok_or("--env takes KEY=VALUE, with a name before the =")?;
                parsed.env.push((key, value));
            }
            ("--cwd", Some(&cwd)) if parsed.cwd.is_none() => parsed.cwd = Some(cwd),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(parsed)
}

/// `mcp add`: sets up the MCP server `name`, replacing one of that name.
pub(crate) fn mcp_add(args: McpAddArgs) -> Result<(), String> {
    mcp_servers::check_name(args.name)?;
    let path = config_path()?;
    let mut config = load(&path)?;
    if !config.mcp.contains_key(args.name) && config.mcp.len() >= mcp_servers::MAX_SERVERS {
        return Err(format!(
            "this machine runs {} MCP servers at most; remove one first",
            mcp_servers::MAX_SERVERS
        ));
    }
    let command = mcp_servers::resolve_command(args.command)?;
    let cwd = args.cwd.map(folders::resolve_folder).transpose()?;
    let server = McpConfig {
        command,
        args: args.args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: args
            .env
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        cwd,
    };
    let shown = shown_command(&server);
    let replaced = config.mcp.insert(args.name.to_owned(), server).is_some();
    save(&path, &config)?;
    println!(
        "{} the MCP server {}: {shown}. A running director-machine starts it within 2 seconds. \
         Your chats on this machine ask you before each call to its tools, until you allow them \
         in a chat's Config.",
        if replaced { "Replaced" } else { "Added" },
        args.name
    );
    Ok(())
}

/// `mcp remove <name>`.
pub(crate) fn mcp_remove(name: &str) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    if config.mcp.remove(name).is_none() {
        return Err(format!("no MCP server is named {name}"));
    }
    save(&path, &config)?;
    println!(
        "Removed the MCP server {name}. A running director-machine stops it within 2 seconds, \
         and your chats are told its tools are gone."
    );
    Ok(())
}

/// `harness add <kind> [--program <path>]`: offers Claude Code or Codex to the owner's chats on
/// this machine, running the program found on PATH, or `program`. Asks it what it offers first,
/// and says so, so a CLI that isn't signed in is caught here.
pub(crate) fn harness_add(kind: &str, program: Option<&str>) -> Result<(), String> {
    let kind = HarnessKind::parse(kind).ok_or(USAGE)?;
    let program = mcp_servers::resolve_command(program.unwrap_or(kind.name()))?;
    let path = config_path()?;
    let mut config = load(&path)?;
    let probed = runtime()?.block_on(harness::probe(kind, &program, harness::PROBE_WAIT));
    let replaced = config
        .harnesses
        .insert(
            kind,
            HarnessConfig {
                program: program.clone(),
            },
        )
        .is_some();
    save(&path, &config)?;
    println!(
        "{} {} {} at {}. A running director-machine offers it within 2 seconds. The Director \
         can hire workers on it; each command it runs goes through your chats' rules first.",
        if replaced { "Replaced" } else { "Added" },
        kind.label(),
        probed.report.version,
        program.display()
    );
    print_notes(&probed.report);
    Ok(())
}

/// `harness remove <kind>`.
pub(crate) fn harness_remove(kind: &str) -> Result<(), String> {
    let kind = HarnessKind::parse(kind).ok_or(USAGE)?;
    let path = config_path()?;
    let mut config = load(&path)?;
    if config.harnesses.remove(&kind).is_none() {
        return Err(format!("{} isn't offered here", kind.label()));
    }
    save(&path, &config)?;
    println!(
        "Removed {}. A running director-machine stops offering it within 2 seconds.",
        kind.label()
    );
    Ok(())
}

pub(crate) fn print_notes(report: &harness::HarnessReport) {
    for problem in &report.problems {
        println!("         Problem: {problem}");
    }
    for warning in &report.warnings {
        println!("         Warning: {warning}");
    }
}

/// A server's command line for `status` and `mcp add`: never its `--env` values.
pub(crate) fn shown_command(server: &McpConfig) -> String {
    let mut shown = server.command.display().to_string();
    for arg in &server.args {
        shown.push(' ');
        shown.push_str(arg);
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_add_takes_env_and_a_folder_before_the_command_and_its_arguments_after() {
        let parsed = parse_mcp_add(&[
            "github",
            "--env",
            "TOKEN=a=b",
            "--cwd",
            "~/w",
            "--env",
            "EMPTY=",
            "--",
            "npx",
            "-y",
            "--env",
            "pkg",
        ]);
        assert_eq!(
            parsed,
            Ok(McpAddArgs {
                name: "github",
                env: vec![("TOKEN", "a=b"), ("EMPTY", "")],
                cwd: Some("~/w"),
                command: "npx",
                args: vec!["-y", "--env", "pkg"],
            })
        );
        for bad in [
            &["github", "npx"][..],
            &["github", "--"],
            &["--", "npx"],
            &["github", "--cwd", "a", "--cwd", "b", "--", "npx"],
            &["github", "--env", "--", "npx"],
            &["github", "--port", "1", "--", "npx"],
        ] {
            assert_eq!(parse_mcp_add(bad), Err(USAGE.to_owned()), "{bad:?}");
        }
        // A value with no name is refused without repeating it: it may be a secret.
        for bad in ["SECRET", "=SECRET"] {
            let err = parse_mcp_add(&["github", "--env", bad, "--", "npx"]).unwrap_err();
            assert!(
                err.contains("KEY=VALUE") && !err.contains("SECRET"),
                "{err}"
            );
        }
    }

    #[test]
    fn a_window_is_a_whole_number_of_tokens_up_to_the_limit() {
        assert_eq!(parse_window("32768"), Ok(32_768));
        assert_eq!(parse_window("10000000"), Ok(MAX_WINDOW));
        for bad in ["0", "10000001", "-1", "32k", "", " 8192"] {
            assert!(parse_window(bad).is_err(), "{bad:?}");
        }
    }
}
