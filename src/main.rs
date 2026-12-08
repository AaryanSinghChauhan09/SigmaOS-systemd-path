#![forbid(unsafe_code)]
//! SigmaOS-systemd-path — .path unit CLI.
//!
//! Commands:
//!   list                  all .path units
//!   show <unit>           parsed watches + activated unit
//!   eval <unit>           evaluate watches against live fs
//!   live                  systemctl list-units --type=path
//!   parse <file>          parse a .path file
//!
//! Env: SIGMAOS_SYSTEMCTL, SIGMAOS_PATH_DIRS.

use std::process::ExitCode;

use systemd_path::{
    all_path_units, eval_unit, list_path_units_live, load_path_unit, parse_path_unit,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-systemd-path: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("usage: sigmaos-systemd-path <list|show|eval|live|parse> ...");
    ExitCode::from(2)
}

fn print_unit(name: &str, u: &systemd_path::PathUnit) {
    println!("{name} → {}", u.activated_unit());
    for w in &u.watches {
        println!("  {:?} {}", w.kind, w.path);
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    match cmd.as_str() {
        "list" => {
            let units = all_path_units();
            if units.is_empty() {
                println!("no .path units found");
            }
            for (n, u) in units {
                print_unit(&n, &u);
            }
            ExitCode::SUCCESS
        }
        "show" => {
            let Some(n) = args.get(1) else { return usage() };
            match load_path_unit(n) {
                Ok(u) => {
                    print_unit(n, &u);
                    println!("make_directory: {}", u.make_directory);
                    println!("unit: {:?}", u.unit);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "eval" => {
            let Some(n) = args.get(1) else { return usage() };
            match load_path_unit(n) {
                Ok(mut u) => match eval_unit(&mut u) {
                    Ok(fired) => {
                        println!("{}", if fired { "TRIGGERED" } else { "waiting" });
                        for w in &u.watches {
                            println!("  {:?} {} → {}", w.kind, w.path, w.triggered);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e),
                },
                Err(e) => fail(e),
            }
        }
        "live" => match list_path_units_live() {
            Ok(v) => {
                for (unit, state, desc) in v {
                    println!("{unit}\t{state}\t{desc}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "parse" => {
            let Some(f) = args.get(1) else { return usage() };
            match std::fs::read_to_string(f) {
                Ok(text) => {
                    let name = std::path::Path::new(f)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("path");
                    let u = parse_path_unit(name, &text);
                    print_unit(name, &u);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        _ => usage(),
    }
}
