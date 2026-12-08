// services/nilupd/src/main.rs — Onuron OS A/B System Update daemon/CLI.
// Thin CLI over the `nilupd` library crate.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use nilpkg::get_key_dir;
use nilupd::{
    apply_any, apply_payload, boot_status, check_slot, fetch_payload, fetch_update,
    get_install_root, initialize_install_root, mark_boot_successful, record_boot_attempt, rollback,
    status, verify_any, verify_payload, FetchUpdateOptions,
};

fn print_help() {
    println!("=========================================================");
    println!("     Onuron OS A/B System Update (nilupd)                ");
    println!("=========================================================");
    println!("Usage:");
    println!(
        "  nilupd verify <update-dir>   — Verify a signed update (image or multi-file payload)"
    );
    println!("  nilupd apply <update-dir> [--install-root DIR] [--key-dir DIR]");
    println!("                               — Verify and atomically apply to the inactive slot");
    println!("  nilupd verify-payload <dir>  — Verify a multi-file payload manifest and every file digest");
    println!("  nilupd apply-payload <dir> [--install-root DIR] [--key-dir DIR]");
    println!(
        "                               — Stage, verify and atomically apply a multi-file payload"
    );
    println!("  nilupd fetch <manifest-url> [--image <url>] [--apply] [--allow-insecure]");
    println!("                               — Fetch signed OTA update over HTTPS, verify, and optionally apply");
    println!("  nilupd fetch-payload <manifest-url> [--base <url>] [--apply] [--allow-insecure]");
    println!("                               — Fetch a signed multi-file payload (manifest + files), verify, optionally apply");
    println!("  nilupd rollback              — Flip back to the previously active slot");
    println!("  nilupd status                — Show the active slot and running image hash");
    println!(
        "  nilupd check-slot <A|B>      — Verify a slot is complete (image digest or payload tree)"
    );
    println!("  nilupd init-root <dir> <image> — Initialise an A/B install root (tests/recovery)");
    println!("  nilupd boot-status           — Show bootloader/boot-control slot state & tries remaining");
    println!("  nilupd boot-mark-success     — Confirm current boot candidate successful (clears rollback)");
    println!("  nilupd boot-attempt          — Record candidate boot attempt (tests auto-rollback limit)");
    println!("  nilupd daemon                — Recover any interrupted update, then run");
    println!("  nilupd help                  — Show this message");
    println!("=========================================================");
}

/// Parse an apply command's target directory plus optional explicit paths.
///
/// The product defaults are unchanged: `--install-root` defaults to
/// `get_install_root()` and `--key-dir` to the system trust store. The flags
/// are for applying to a mounted image or a test root; they never change what
/// the daemon uses when it runs from nilinit.
fn parse_apply_targets(
    args: &[String],
    usage: &str,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let Some(dir) = args.first() else {
        return Err(format!("Usage: {usage}"));
    };
    let mut install_root = get_install_root();
    let mut key_dir = get_key_dir();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--install-root" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or("--install-root requires a directory argument")?;
                install_root = PathBuf::from(value);
            }
            "--key-dir" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or("--key-dir requires a directory argument")?;
                key_dir = PathBuf::from(value);
            }
            other => return Err(format!("Unknown option '{other}'")),
        }
        i += 1;
    }
    Ok((PathBuf::from(dir), install_root, key_dir))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 || args[1] == "help" || args[1] == "--help" {
        print_help();
        return ExitCode::SUCCESS;
    }

    let failure = |label: &str, e: String| -> ExitCode {
        eprintln!("[ERROR] {label} failed: {e}");
        ExitCode::FAILURE
    };

    match args[1].as_str() {
        "verify" => {
            let Some(dir) = args.get(2) else {
                eprintln!("Usage: nilupd verify <update-dir>");
                return ExitCode::FAILURE;
            };
            match verify_any(Path::new(dir), &get_key_dir()).and_then(|update| {
                let digest = update.digest()?;
                Ok((update, digest))
            }) {
                Ok((update, digest)) => {
                    println!(
                        "[nilupd] Verified {} update '{}' v{} targeting slot {} ({} {}…)",
                        update.format().as_str(),
                        update.name(),
                        update.version(),
                        update.target_slot(),
                        if update.format().as_str() == "payload" {
                            "tree"
                        } else {
                            "image"
                        },
                        &digest[..16.min(digest.len())]
                    );
                    println!(
                        "[nilupd] Note: update trust only; measured boot / TPM is not implemented."
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => failure("Verification", e),
            }
        }
        "apply" => {
            let (dir, install_root, key_dir) = match parse_apply_targets(
                &args[2..],
                "nilupd apply <update-dir> [--install-root DIR] [--key-dir DIR]",
            ) {
                Ok(paths) => paths,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::FAILURE;
                }
            };
            match apply_any(&dir, &install_root, &key_dir) {
                Ok(format) => {
                    println!(
                        "[nilupd] Applied {} update to the inactive slot",
                        format.as_str()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => failure("Update", e),
            }
        }
        "verify-payload" => {
            let Some(dir) = args.get(2) else {
                eprintln!("Usage: nilupd verify-payload <payload-dir>");
                return ExitCode::FAILURE;
            };
            match verify_payload(Path::new(dir), &get_key_dir()) {
                Ok(manifest) => {
                    println!(
                        "[nilupd] Verified payload '{}' v{} targeting slot {} ({} files)",
                        manifest.name,
                        manifest.version,
                        manifest.target_slot,
                        manifest.files.len()
                    );
                    println!(
                        "[nilupd] Note: update trust only; measured boot / TPM is not implemented."
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => failure("Payload verification", e),
            }
        }
        "apply-payload" => {
            let (dir, install_root, key_dir) = match parse_apply_targets(
                &args[2..],
                "nilupd apply-payload <payload-dir> [--install-root DIR] [--key-dir DIR]",
            ) {
                Ok(paths) => paths,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::FAILURE;
                }
            };
            match apply_payload(&dir, &install_root, &key_dir) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => failure("Payload update", e),
            }
        }
        "fetch" => {
            let Some(manifest_url) = args.get(2) else {
                eprintln!("Usage: nilupd fetch <manifest-url> [--image <url>] [--apply] [--allow-insecure]");
                return ExitCode::FAILURE;
            };
            let mut image_url: Option<String> = None;
            let mut do_apply = false;
            let mut allow_insecure = false;
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "--image" => {
                        let Some(v) = args.get(i + 1) else {
                            eprintln!("--image requires a URL");
                            return ExitCode::FAILURE;
                        };
                        image_url = Some(v.clone());
                        i += 2;
                    }
                    "--apply" => {
                        do_apply = true;
                        i += 1;
                    }
                    "--allow-insecure" => {
                        allow_insecure = true;
                        i += 1;
                    }
                    other => {
                        eprintln!("Unknown fetch option '{other}'");
                        return ExitCode::FAILURE;
                    }
                }
            }
            let staging_root = get_install_root().join("staging");
            let opts = FetchUpdateOptions { allow_insecure };
            match fetch_update(
                manifest_url,
                image_url.as_deref(),
                &staging_root,
                &get_key_dir(),
                &opts,
            ) {
                Ok(fetched) => {
                    println!(
                        "[nilupd] Fetched and verified '{}' v{} -> {}",
                        fetched.manifest.name,
                        fetched.manifest.version,
                        fetched.staging_dir.display()
                    );
                    if do_apply {
                        let res =
                            apply_any(&fetched.staging_dir, &get_install_root(), &get_key_dir());
                        let _ = std::fs::remove_dir_all(&fetched.staging_dir);
                        match res {
                            Ok(_) => ExitCode::SUCCESS,
                            Err(e) => failure("Apply fetched update", e),
                        }
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => failure("Fetch", e),
            }
        }
        "fetch-payload" => {
            let Some(manifest_url) = args.get(2) else {
                eprintln!(
                    "Usage: nilupd fetch-payload <manifest-url> [--base <url>] [--apply] [--allow-insecure]"
                );
                return ExitCode::FAILURE;
            };
            let mut base_url: Option<String> = None;
            let mut do_apply = false;
            let mut allow_insecure = false;
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "--base" => {
                        let Some(v) = args.get(i + 1) else {
                            eprintln!("--base requires a URL");
                            return ExitCode::FAILURE;
                        };
                        base_url = Some(v.clone());
                        i += 2;
                    }
                    "--apply" => {
                        do_apply = true;
                        i += 1;
                    }
                    "--allow-insecure" => {
                        allow_insecure = true;
                        i += 1;
                    }
                    other => {
                        eprintln!("Unknown fetch-payload option '{other}'");
                        return ExitCode::FAILURE;
                    }
                }
            }
            let staging_root = get_install_root().join("staging");
            let opts = FetchUpdateOptions { allow_insecure };
            match fetch_payload(
                manifest_url,
                base_url.as_deref(),
                &staging_root,
                &get_key_dir(),
                &opts,
            ) {
                Ok(staged) => {
                    println!(
                        "[nilupd] Fetched and verified payload -> {}",
                        staged.display()
                    );
                    if do_apply {
                        let res = apply_payload(&staged, &get_install_root(), &get_key_dir());
                        let _ = std::fs::remove_dir_all(&staged);
                        match res {
                            Ok(()) => ExitCode::SUCCESS,
                            Err(e) => failure("Apply fetched payload", e),
                        }
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => failure("Payload fetch", e),
            }
        }
        "init-root" => {
            let (Some(dir), Some(image)) = (args.get(2), args.get(3)) else {
                eprintln!("Usage: nilupd init-root <install-root> <initial-image>");
                return ExitCode::FAILURE;
            };
            match std::fs::read(image) {
                Ok(bytes) => match initialize_install_root(Path::new(dir), &bytes) {
                    Ok(()) => {
                        println!("[nilupd] Initialised install root at {dir}");
                        ExitCode::SUCCESS
                    }
                    Err(e) => failure("Init install root", e),
                },
                Err(e) => failure("Read initial image", e.to_string()),
            }
        }
        "check-slot" => {
            let Some(slot) = args.get(2) else {
                eprintln!("Usage: nilupd check-slot <A|B>");
                return ExitCode::FAILURE;
            };
            match check_slot(&get_install_root(), slot) {
                Ok(meta) => {
                    println!(
                        "SLOT {slot} OK ({}, digest {})",
                        if meta.format.is_empty() {
                            "image"
                        } else {
                            &meta.format
                        },
                        &meta.image_sha256[..16.min(meta.image_sha256.len())]
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => failure("Slot check", e),
            }
        }
        "rollback" => match rollback(&get_install_root()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => failure("Rollback", e),
        },
        "status" => match status(&get_install_root()) {
            Ok(s) => {
                println!("[nilupd] Active slot: {}", s.active_slot);
                println!(
                    "[nilupd] Running {} digest: {}",
                    if s.running_format.is_empty() {
                        "image"
                    } else {
                        &s.running_format
                    },
                    s.running_image_sha256
                );
                println!(
                    "[nilupd] Pending update journal: {}",
                    if s.pending { "yes" } else { "no" }
                );
                for slot in &s.slots {
                    println!(
                        "  slot {}: {}{}",
                        slot.slot,
                        if slot.active { "active" } else { "inactive" },
                        match (&slot.version, &slot.image_sha256) {
                            (Some(v), Some(h)) => format!("  v{v}  {}", &h[..16.min(h.len())]),
                            _ => String::new(),
                        }
                    );
                }
                if let Some(bc) = &s.boot_control {
                    println!(
                        "[nilupd] Boot Control Backend: {} (simulated: {})",
                        bc.backend_name, bc.is_simulated
                    );
                    println!(
                        "  current boot slot: {}, fallback: {}",
                        bc.current_slot, bc.fallback_slot
                    );
                    for bs in &bc.slots {
                        println!(
                            "  slot {}: successful={}, tries_remaining={}, bootable={}",
                            bs.slot, bs.is_successful, bs.tries_remaining, bs.is_bootable
                        );
                    }
                }
                ExitCode::SUCCESS
            }
            Err(e) => failure("Status", e),
        },
        "boot-status" => match boot_status(&get_install_root()) {
            Ok(bc) => {
                println!("[nilupd] Boot Control Backend: {}", bc.backend_name);
                println!(
                    "  current slot: {}, fallback slot: {}",
                    bc.current_slot, bc.fallback_slot
                );
                for bs in &bc.slots {
                    println!(
                        "  slot {}: active={}, successful={}, tries_remaining={}, bootable={}",
                        bs.slot, bs.is_active, bs.is_successful, bs.tries_remaining, bs.is_bootable
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => failure("Boot Status", e),
        },
        "boot-mark-success" => match mark_boot_successful(&get_install_root()) {
            Ok(()) => {
                println!("[nilupd] Boot marked successful. Rollback timer cleared.");
                ExitCode::SUCCESS
            }
            Err(e) => failure("Mark Boot Successful", e),
        },
        "boot-attempt" => match record_boot_attempt(&get_install_root()) {
            Ok(slot) => {
                println!("[nilupd] Recorded boot attempt for slot {slot}. Boot succeeded.");
                ExitCode::SUCCESS
            }
            Err(e) => failure("Boot Attempt", e),
        },
        "daemon" | "run" => {
            nilupd::run_daemon();
        }
        cmd => {
            eprintln!("Unknown command '{cmd}'. Type 'nilupd help' for usage.");
            ExitCode::FAILURE
        }
    }
}
