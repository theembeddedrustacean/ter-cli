//! `ter venues`: where this machine can run exercises, and what each place
//! can see. Needs no account.

use std::path::Path;

use serde_json::{Value, json};
use ter_flash::{PortKind, Tool};
use ter_telemetry::local::Local;
use ter_telemetry::sim86::Sim86;
use ter_telemetry::wokwi::Wokwi;
use ter_telemetry::{EventKinds, Kind};

use crate::hw::PORT_ENV;
use crate::output::{CliError, print_json};
use crate::survey::{Survey, survey};

fn kinds(k: &EventKinds) -> Vec<String> {
    k.iter().map(Kind::to_string).collect()
}

pub fn run(json: bool) -> Result<(), CliError> {
    let Survey {
        tools,
        ports,
        port_env,
        drives,
        unmounted,
        wokwi_cli,
        wokwi_token,
    } = survey();
    let tools: Vec<(&str, Option<String>)> = tools
        .into_iter()
        .map(|(t, p)| (t, p.map(|p| p.display().to_string())))
        .collect();
    let boards: Vec<Value> = ports
        .into_iter()
        .map(|p| {
            // What a bare board on this port shows, flashed by its tool.
            let tool = if p.kind == PortKind::Probe {
                Tool::ProbeRs {
                    chip: String::new(),
                }
            } else {
                Tool::Espflash { chip: None }
            };
            json!({
                "port": p.path,
                "kind": p.kind.to_string(),
                "usb": p.usb,
                "product": p.product,
                "provides": kinds(&Local::provides_on(&tool, p.kind)),
            })
        })
        .collect();
    // A UF2 board in its bootloader shows a drive, not a port; ter flashes
    // it itself.
    let uf2_provides: EventKinds = Local::provides_on(
        &Tool::Uf2 {
            family: &ter_flash::uf2::RP2040,
        },
        PortKind::Other,
    );
    let uf2_drives: Vec<Value> = drives
        .iter()
        .map(|d| {
            json!({
                "drive": d.path,
                "board": d.board(),
                "family": d.family().map(|f| f.name),
                "provides": kinds(&uf2_provides),
            })
        })
        .collect();
    let unmounted: Vec<String> = unmounted.iter().map(|d| d.display().to_string()).collect();
    let local_ready = (tools.iter().any(|(_, p)| p.is_some())
        && (!boards.is_empty() || port_env.is_some()))
        || !uf2_drives.is_empty();

    let wokwi_cli = wokwi_cli.map(|p| p.display().to_string());
    let wokwi_token = wokwi_token.is_some();
    let wokwi_provides: EventKinds = Wokwi::PROVIDES.into();
    // What this machine has for sim86, found as `ter serve` finds it:
    // nothing is asked of the service.
    let sim86_provides: EventKinds = Sim86::PROVIDES.into();
    let sim86_missing = crate::sim86::setup().err().map(|e| e.message);

    let answer = json!({
        "venues": [
            {
                "name": "local",
                "mode": "hardware",
                "ready": local_ready,
                "boards": boards,
                "uf2_drives": uf2_drives,
                "uf2_unmounted": unmounted,
                "port_env": port_env,
                "tools": tools.iter().map(|(t, p)| (t.to_string(), json!(p))).collect::<serde_json::Map<_, _>>(),
            },
            {
                "name": "wokwi",
                "mode": "simulation",
                "ready": wokwi_cli.is_some() && wokwi_token,
                "provides": kinds(&wokwi_provides),
                "wokwi_cli": wokwi_cli,
                "token": wokwi_token,
            },
            {
                "name": "sim86",
                "mode": "simulation",
                "ready": sim86_missing.is_none(),
                "provides": kinds(&sim86_provides),
                "reason": sim86_missing,
            }
        ],
        "instruments": [],
    });
    if json {
        print_json(&answer);
        return Ok(());
    }

    println!("local (hardware): your board on USB");
    if boards.is_empty() && uf2_drives.is_empty() {
        println!("  no board found on USB");
    }
    for b in &boards {
        println!(
            "  {}  {}{}  sees {}",
            b["port"].as_str().unwrap_or_default(),
            b["kind"].as_str().unwrap_or_default(),
            b["usb"]
                .as_str()
                .map(|u| format!(" ({u})"))
                .unwrap_or_default(),
            b["provides"]
                .as_array()
                .map(|a| a
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default()
        );
    }
    for d in &drives {
        println!(
            "  {}  UF2 drive of {}  flashed by ter; sees {} once the program sets up USB serial",
            d.path.display(),
            d.board(),
            kinds(&uf2_provides).join(", ")
        );
    }
    for disk in &unmounted {
        println!("{}", unmounted_line(disk));
    }
    if let Some(p) = &port_env {
        println!("  {PORT_ENV}={p}");
    }
    for (t, p) in &tools {
        match p {
            Some(p) => println!("  {t}: {p}"),
            None => println!("  {t}: not installed"),
        }
    }
    println!("  pins, power and buttons: not seen without the telemetry board");
    println!();
    println!(
        "wokwi (simulation): sees {}",
        kinds(&wokwi_provides).join(", ")
    );
    match &wokwi_cli {
        Some(p) => println!("  wokwi-cli: {p}"),
        None => println!("  wokwi-cli: not installed (ter installs it at the first simulated run)"),
    }
    println!(
        "  token: {}",
        if wokwi_token {
            "set"
        } else {
            "none (ter asks for one at the first simulated run)"
        }
    );
    println!();
    println!(
        "sim86 (simulation): sees {}",
        kinds(&sim86_provides).join(", ")
    );
    println!("{}", sim86_line(sim86_missing.as_deref()));
    println!();
    println!("instruments: none");
    Ok(())
}

/// A UF2 bootloader ter cannot use yet, and how to mount it.
fn unmounted_line(disk: &str) -> String {
    format!(
        "  {disk}  UF2 bootloader, not mounted\n      mount it: {}",
        ter_flash::drive::how_to_mount(Path::new(disk))
    )
}

/// Whether this machine is set up for sim86, or what it lacks.
fn sim86_line(missing: Option<&str>) -> String {
    match missing {
        None => "  installed, with a key".to_string(),
        Some(why) => format!("  not ready: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim86_says_whether_it_is_set_up_or_what_it_lacks() {
        assert_eq!(sim86_line(None), "  installed, with a key");
        assert_eq!(
            sim86_line(Some("sim86 is not installed.")),
            "  not ready: sim86 is not installed."
        );
    }

    #[test]
    fn an_unmounted_bootloader_comes_with_both_ways_to_mount_it() {
        assert_eq!(
            unmounted_line("/dev/sdb1"),
            "  /dev/sdb1  UF2 bootloader, not mounted\n      mount it: \
             `udisksctl mount -b /dev/sdb1`; where that is refused (over ssh, with no \
             desktop), `sudo mount -o uid=$(id -u),gid=$(id -g) /dev/sdb1 <dir>`, then \
             `sudo umount <dir>` once the board has restarted"
        );
    }
}
