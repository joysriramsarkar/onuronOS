// runtime/nilhal/src/bin/halctl.rs — HAL Inspection & Diagnostic CLI
use nilhal::{HalDevice, NilHal};
use std::env;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        println!("Usage: halctl <light|camera|fingerprint|audio|sensors|capabilities>");
        println!("  capabilities  print the active backend's capability matrix as JSON");
        return;
    }

    let hal_name = &args[1];
    if hal_name == "capabilities" {
        let matrix = NilHal::auto().capability_matrix();
        match serde_json::to_string_pretty(&matrix) {
            Ok(json) => println!("{json}"),
            Err(err) => eprintln!("[ERROR] could not serialize capability matrix: {err}"),
        }
        return;
    }

    println!("Probing HAL module: {}...", hal_name);
    match HalDevice::load(hal_name) {
        Ok(dev) => println!("[SUCCESS] Loaded HAL: {}", dev.get_name()),
        Err(e) => eprintln!("[ERROR] Failed to load HAL '{}': {}", hal_name, e),
    }
}
