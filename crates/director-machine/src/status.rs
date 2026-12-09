//! `status` and `version`.

use crate::config::{LockConfig, ModelsConfig, config_path, load};
use crate::setup::{print_notes, shown_command};
use crate::{own_path, runtime};
use director_machine::folders::SharedFolder;
use director_machine::harness::{self};
use director_machine::update;

pub(crate) fn status() -> Result<(), String> {
    let path = config_path()?;
    let config = load(&path)?;
    println!("Server:  {}", config.server);
    println!("Machine: {}", config.machine_id);
    println!("Config:  {}", path.display());
    if config.roots.is_empty() {
        println!("Shares nothing yet: director-machine share <folder>");
    }
    for share in config.roots.iter().map(|root| SharedFolder::of(root)) {
        let whole = if share.whole_drive {
            " (whole drive)"
        } else {
            ""
        };
        println!("Shares:  {}{whole}", share.path);
    }
    match &config.models {
        Some(ModelsConfig { url, window }) => {
            let stated = window.map_or_else(
                || "context window not stated (--window)".to_owned(),
                |tokens| format!("{tokens} tokens of context"),
            );
            println!("Models:  {url} ({stated})");
        }
        None => println!("Offers no models: director-machine models <url>"),
    }
    if config.shell {
        println!("Shell:   on (director-machine shell off turns it off)");
    } else {
        println!("Shell:   off (director-machine shell on turns it on)");
    }
    match &config.lock {
        Some(LockConfig {
            hours, passkeys, ..
        }) => {
            let names: Vec<&str> = passkeys.iter().map(|pinned| pinned.name.as_str()).collect();
            println!(
                "Lock:    on, {hours} h per unlock, opened by {}",
                names.join(", ")
            );
        }
        None => println!("Lock:    off (director-machine lock on turns it on)"),
    }
    if config.free.is_always() {
        println!("Free:    always (director-machine free sets when)");
    } else {
        println!("Free:    when {}", config.free.describe());
    }
    let runtime = runtime()?;
    let hardware = runtime.block_on(crate::hardware::read());
    println!("Has:     {}", crate::hardware::describe(&hardware));
    if config.mcp.is_empty() {
        println!("MCP:     none (director-machine mcp add <name> -- <command>)");
    }
    for (name, server) in &config.mcp {
        let mut line = format!("MCP:     {name}: {}", shown_command(server));
        if !server.env.is_empty() {
            let names: Vec<&str> = server.env.keys().map(String::as_str).collect();
            line.push_str(&format!(" (env: {})", names.join(", ")));
        }
        if let Some(cwd) = &server.cwd {
            line.push_str(&format!(" in {}", cwd.display()));
        }
        println!("{line}");
    }
    if config.harnesses.is_empty() {
        println!("Harness: none (director-machine harness add claude|codex)");
    } else {
        for (kind, harness) in &config.harnesses {
            let probed =
                runtime.block_on(harness::probe(*kind, &harness.program, harness::PROBE_WAIT));
            println!(
                "Harness: {} {} at {}",
                kind.label(),
                probed.report.version,
                harness.program.display()
            );
            print_notes(&probed.report);
        }
    }
    Ok(())
}

/// `version`: this program's version, target and SHA-256 (`update::version_line`). It reads no
/// config, so it runs on a computer that hasn't joined, and on a new file before it's swapped in.
pub(crate) fn version() -> Result<(), String> {
    let exe = own_path()?;
    let build =
        update::this_build(&exe).map_err(|err| format!("reading {}: {err}", exe.display()))?;
    println!("{}", update::version_line(&build));
    Ok(())
}
