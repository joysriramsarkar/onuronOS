// services/nilkeyd/src/main.rs — Hardware-Backed App Key Lifecycle Daemon
//
// Subcommands (all logic lives in the library crate, `src/lib.rs`):
//   init     --pin <pin> | --pin-file <file>       create the wrapped-key record
//   unwrap   --pin <pin> | --pin-file <file>       write the master key to /run/nilos/master.key
//   rewrap   --old-pin <p> --new-pin <p>           change the PIN without re-encrypting /data
//   encrypt  <in> <out> --pin <p>                  encrypt a file with the master key
//   decrypt  <in> <out> --pin <p>                  decrypt a file with the master key
//   status                                          report KEY_UNLOCKED / KEY_LOCKED
//   fscrypt  [--dir <user-data-dir>] --pin <p>     apply fscrypt v2 to user-data dirs
//   fscrypt lock [--dir <dir>]                     evict the key so a locked device
//                                                  cannot read its user data
//
// Default (no subcommand) runs the socket daemon on /run/nilos/keyd.sock.

use std::path::PathBuf;
use std::thread;
use std::time::Duration;

#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixListener;

use nilkeyd::{
    apply_fscrypt_policy, count_open_handles_under, decrypt_data, default_device_secret_path,
    default_fscrypt_dirs, default_master_key_path, default_record_path, device_secret_fingerprint,
    encrypt_data, init_record, is_unlocked, load_device_secret, load_master_from_file,
    lock_fscrypt_dir, migrate_record_if_needed, read_record, rewrap_record, scrub_master_key_file,
    unwrap_master_key, unwrap_to_file, EvictStatus, UnwrapError,
};

#[cfg(unix)]
const SOCKET_PATH: &str = "/run/nilos/keyd.sock";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1).map(String::as_str) {
        None | Some("daemon") => run_daemon(),
        Some("init") => cmd_init(&args[2..]),
        Some("unwrap") => cmd_unwrap(&args[2..]),
        Some("rewrap") => cmd_rewrap(&args[2..]),
        Some("encrypt") => cmd_encrypt(&args[2..]),
        Some("decrypt") => cmd_decrypt(&args[2..]),
        Some("status") => cmd_status(&args[2..]),
        Some("fscrypt") => cmd_fscrypt(&args[2..]),
        Some("-h") | Some("--help") | Some("help") => {
            usage();
            0
        }
        Some(other) => {
            eprintln!("error: unknown subcommand '{}'", other);
            usage();
            2
        }
    };
    std::process::exit(code);
}

fn usage() {
    eprintln!(
        "usage: nilkeyd [init|unwrap|rewrap|encrypt|decrypt|status|fscrypt [lock]|daemon]\n\
         \n\
         global flags:\n  \
         --record <path>          key record (default /data/nilos/enc_key.json)\n  \
         --device-secret <path>   device secret (env ONURON_DEVICE_SECRET)\n  \
         --master-key <path>      unwrapped master key (default /run/nilos/master.key)\n  \
         --pin <pin> | --pin-file <file>   PIN (env ONURON_PIN)\n  \
         --dir <path>             fscrypt target directory (repeatable;\n  \
                                  default: /data/user, /data/data and other\n  \
                                  user-data dirs, never /data/system or /data/nilos)\n  \
         --force                  overwrite an existing record (init)\n  \
         --print-key              print the raw master key (unwrap; debugging only)\n\
         \n\
         nilkeyd fscrypt lock evicts the kernel key for each target directory;\n\
         a key still in use is reported as NOT locked and exits 1."
    );
}

/// Parsed command-line options shared by the subcommands.
#[derive(Default)]
struct Opts {
    pin: Option<String>,
    pin_file: Option<PathBuf>,
    old_pin: Option<String>,
    new_pin: Option<String>,
    force: bool,
    print_key: bool,
    record: Option<PathBuf>,
    device_secret: Option<PathBuf>,
    master_key: Option<PathBuf>,
    dirs: Vec<PathBuf>,
    positional: Vec<String>,
}

/// Consume the value following a flag.
fn flag_value<'a>(args: &'a [String], i: &mut usize) -> Option<&'a String> {
    if *i + 1 < args.len() {
        *i += 1;
        Some(&args[*i])
    } else {
        None
    }
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pin" => o.pin = flag_value(args, &mut i).cloned(),
            "--pin-file" => o.pin_file = flag_value(args, &mut i).map(PathBuf::from),
            "--old-pin" => o.old_pin = flag_value(args, &mut i).cloned(),
            "--new-pin" => o.new_pin = flag_value(args, &mut i).cloned(),
            "--record" => o.record = flag_value(args, &mut i).map(PathBuf::from),
            "--device-secret" => o.device_secret = flag_value(args, &mut i).map(PathBuf::from),
            "--master-key" => o.master_key = flag_value(args, &mut i).map(PathBuf::from),
            "--dir" => {
                if let Some(dir) = flag_value(args, &mut i) {
                    o.dirs.push(PathBuf::from(dir));
                }
            }
            "--force" => o.force = true,
            "--print-key" => o.print_key = true,
            other if other.starts_with("--") => {
                return Err(format!("unknown flag '{}'", other));
            }
            value => o.positional.push(value.to_string()),
        }
        i += 1;
    }
    Ok(o)
}

fn read_pin_file(path: &PathBuf) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map(|s| s.trim_end_matches(['\n', '\r']).to_string())
        .map_err(|e| format!("could not read PIN file {}: {}", path.display(), e))
}

/// Resolve a PIN from `--pin`, `--pin-file`, or `ONURON_PIN`, in that order.
fn resolve_pin(o: &Opts) -> Result<String, String> {
    if let Some(p) = &o.pin {
        return Ok(p.clone());
    }
    if let Some(f) = &o.pin_file {
        return read_pin_file(f);
    }
    if let Ok(p) = std::env::var("ONURON_PIN") {
        if !p.is_empty() {
            return Ok(p);
        }
    }
    Err("a PIN is required (--pin, --pin-file, or ONURON_PIN)".to_string())
}

fn record_path(o: &Opts) -> PathBuf {
    o.record.clone().unwrap_or_else(default_record_path)
}

fn device_secret_path(o: &Opts) -> PathBuf {
    o.device_secret
        .clone()
        .or_else(|| std::env::var_os("ONURON_DEVICE_SECRET").map(PathBuf::from))
        .unwrap_or_else(default_device_secret_path)
}

fn master_key_path(o: &Opts) -> PathBuf {
    o.master_key.clone().unwrap_or_else(default_master_key_path)
}

/// Load the master key into memory from a file or by unwrapping the record.
fn load_master_in_memory(o: &Opts, pin: &str) -> Result<[u8; nilkeyd::KEY_LEN], String> {
    if let Some(path) = &o.master_key {
        return load_master_from_file(path)
            .map_err(|e| format!("could not read master key: {}", e));
    }
    let record =
        read_record(&record_path(o)).map_err(|e| format!("could not read record: {}", e))?;
    let secret = load_device_secret(&device_secret_path(o))
        .map_err(|e| format!("could not read device secret: {}", e))?;
    let master =
        unwrap_master_key(&record, pin, &secret).map_err(|e| format!("unwrap failed: {}", e))?;
    // Upgrade a legacy (PBKDF2) record in place. A failed rewrite is reported
    // but does not fail the unlock: the key in memory is valid either way.
    match migrate_record_if_needed(&record_path(o), &record, pin, &secret, &master) {
        Ok(true) => eprintln!("[nilkeyd] key record upgraded to Argon2id"),
        Ok(false) => {}
        Err(e) => {
            eprintln!("[nilkeyd] WARNING: unlocked, but the key record was not upgraded: {e}")
        }
    }
    Ok(master)
}

fn cmd_init(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let pin = match resolve_pin(&o) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    match init_record(&record_path(&o), &device_secret_path(&o), &pin, o.force) {
        Ok(record) => {
            println!(
                "initialized key record (device fingerprint {})",
                record.device_secret_fingerprint
            );
            0
        }
        Err(e) => {
            eprintln!("init failed: {}", e);
            1
        }
    }
}

fn cmd_unwrap(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let pin = match resolve_pin(&o) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    if let Err(e) = unwrap_to_file(
        &record_path(&o),
        &device_secret_path(&o),
        &pin,
        &master_key_path(&o),
        o.print_key,
    ) {
        eprintln!("unwrap failed: {}", e);
        return 1;
    }
    match load_master_from_file(&master_key_path(&o)) {
        Ok(master) => {
            // Only a fingerprint is printed by default; the key itself stays on disk.
            println!(
                "unwrapped (master fingerprint {})",
                device_secret_fingerprint(&master)
            );
            0
        }
        Err(e) => {
            eprintln!("unwrapped, but could not reload master key: {}", e);
            1
        }
    }
}

fn cmd_rewrap(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let old_pin = match o.old_pin.clone().or_else(|| o.pin.clone()) {
        Some(p) => p,
        None => {
            eprintln!("error: rewrap requires --old-pin (or --pin)");
            return 2;
        }
    };
    let new_pin = match &o.new_pin {
        Some(p) => p.clone(),
        None => {
            eprintln!("error: rewrap requires --new-pin");
            return 2;
        }
    };
    match rewrap_record(
        &record_path(&o),
        &device_secret_path(&o),
        &old_pin,
        &new_pin,
    ) {
        Ok(master) => {
            println!(
                "rewrapped (master fingerprint {})",
                device_secret_fingerprint(&master.0)
            );
            0
        }
        Err(e) => {
            eprintln!("rewrap failed: {}", e);
            1
        }
    }
}

fn read_blob(path: &str) -> Result<nilkeyd::EncryptedBlob, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("could not read {}: {}", path, e))?;
    serde_json::from_str(&text).map_err(|e| format!("could not parse {}: {}", path, e))
}

fn cmd_encrypt(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    if o.positional.len() < 2 {
        eprintln!("error: encrypt <infile> <outfile>");
        return 2;
    }
    let pin = match resolve_pin(&o) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let master = match load_master_in_memory(&o, &pin) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let plaintext = match std::fs::read(&o.positional[0]) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("could not read {}: {}", o.positional[0], e);
            return 1;
        }
    };
    match encrypt_data(&master, &plaintext) {
        Ok(blob) => {
            let json = match serde_json::to_string_pretty(&blob) {
                Ok(j) => j,
                Err(e) => {
                    eprintln!("serialize failed: {}", e);
                    return 1;
                }
            };
            if let Err(e) = std::fs::write(&o.positional[1], json) {
                eprintln!("could not write {}: {}", o.positional[1], e);
                return 1;
            }
            println!("encrypted");
            0
        }
        Err(e) => {
            eprintln!("encrypt failed: {}", e);
            1
        }
    }
}

fn cmd_decrypt(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    if o.positional.len() < 2 {
        eprintln!("error: decrypt <infile> <outfile>");
        return 2;
    }
    let pin = match resolve_pin(&o) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    // A wrong PIN fails here, before any plaintext is produced.
    let master = match load_master_in_memory(&o, &pin) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let blob = match read_blob(&o.positional[0]) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    match decrypt_data(&master, &blob) {
        Ok(plaintext) => {
            if let Err(e) = std::fs::write(&o.positional[1], plaintext) {
                eprintln!("could not write {}: {}", o.positional[1], e);
                return 1;
            }
            println!("decrypted");
            0
        }
        Err(e) => {
            eprintln!("decrypt failed: {}", e);
            1
        }
    }
}

fn cmd_status(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let record = record_path(&o);
    let secret = device_secret_path(&o);
    let master = master_key_path(&o);

    let record_state = match read_record(&record) {
        Ok(r) => format!(
            "present (device fingerprint {})",
            r.device_secret_fingerprint
        ),
        Err(UnwrapError::Io(_)) => "missing".to_string(),
        Err(e) => format!("unreadable ({})", e),
    };
    println!("record:        {} ({})", record_state, record.display());
    println!(
        "device secret: {} ({})",
        if secret.exists() {
            "present"
        } else {
            "missing"
        },
        secret.display()
    );
    if is_unlocked(&record, &master) {
        println!("state:         KEY_UNLOCKED");
    } else {
        println!("state:         KEY_LOCKED");
    }
    println!(
        "master key:    {} ({})",
        if master.exists() { "present" } else { "absent" },
        master.display()
    );
    0
}

/// Apply the master key's policy to each target, printing one line per target.
/// Returns the number of targets that could not be encrypted.
fn apply_fscrypt_dirs(dirs: &[PathBuf], master: &[u8]) -> usize {
    let mut failures = 0usize;
    let mut applied = 0usize;
    for dir in dirs {
        // A policy must be set before files are created, so create the target
        // if the user has not used that feature yet. Off Linux there is no
        // fscrypt, and creating `/data/...` on a dev host would be a stray side
        // effect, so let apply_fscrypt_policy report the platform instead.
        if cfg!(target_os = "linux") {
            if let Err(e) = std::fs::create_dir_all(dir) {
                eprintln!("fscrypt: {}: cannot create: {}", dir.display(), e);
                failures += 1;
                continue;
            }
        }
        let result = apply_fscrypt_policy(dir, master);
        if result.applied {
            println!("fscrypt: {}", result.detail);
            applied += 1;
        } else {
            eprintln!("fscrypt: {}: {}", dir.display(), result.detail);
            failures += 1;
        }
    }
    // The settings screen checks this marker instead of guessing. It only
    // records that a kernel policy was applied to user data; it is not a
    // secret and is only meaningful after unlock.
    if applied > 0 && dirs.iter().any(|d| d.starts_with("/data")) {
        let marker = std::path::Path::new("/data/.fscrypt");
        if let Ok(mut f) = std::fs::File::create(marker) {
            use std::io::Write as _;
            let _ = writeln!(f, "active: {applied} target(s)");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(marker, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    failures
}

/// Evict the fscrypt v2 key for each target so a locked device cannot read its
/// user data. Requires no PIN: the key identifier comes from each directory's
/// own policy. A key the kernel cannot evict (open files, other keyring users)
/// is reported as NOT locked and makes the command exit 1.
fn cmd_fscrypt_lock(o: &Opts) -> i32 {
    // Default: the same user-data set the unlock path encrypts. `--dir`
    // (repeatable) narrows or overrides it.
    let custom_targets = !o.dirs.is_empty();
    let dirs = if custom_targets {
        o.dirs.clone()
    } else {
        default_fscrypt_dirs()
    };

    let mut failures = 0usize;
    let mut evicted = 0usize;
    let mut already = 0usize;
    let mut plain = 0usize;
    for dir in &dirs {
        let result = lock_fscrypt_dir(dir);
        match result.status {
            EvictStatus::Evicted => {
                println!("fscrypt: {}", result.detail);
                evicted += 1;
            }
            EvictStatus::AlreadyLocked => {
                println!("fscrypt: {}", result.detail);
                already += 1;
            }
            EvictStatus::NotEncrypted => {
                println!("fscrypt: {}", result.detail);
                plain += 1;
            }
            EvictStatus::StillResident => {
                // The kernel reports FILES_BUSY as a flag, not a count. A
                // best-effort /proc scan can still say how many handles are
                // visible; label it as such instead of inventing a number.
                let handles = count_open_handles_under(dir)
                    .map(|n| {
                        format!(
                            "; ~{} open handle(s) under this path (best-effort /proc scan)",
                            n
                        )
                    })
                    .unwrap_or_default();
                eprintln!("fscrypt: {}{}", result.detail, handles);
                failures += 1;
            }
            EvictStatus::Failed => {
                eprintln!("fscrypt: {}", result.detail);
                failures += 1;
            }
        }
    }

    // The kernel key is the gate; the unwrapped copy in tmpfs is a second one.
    // Remove it only for a full default-target lock: with a custom `--dir`
    // subset the other directories' keys may still be resident and `status`
    // would then lie about the device being locked.
    if failures == 0 && !custom_targets {
        let master = master_key_path(o);
        match scrub_master_key_file(&master) {
            Ok(true) => println!(
                "fscrypt: master key removed from {} (re-derived from the PIN on unlock)",
                master.display()
            ),
            Ok(false) => {}
            Err(e) => eprintln!(
                "fscrypt: warning: could not remove the unwrapped master key {}: {}",
                master.display(),
                e
            ),
        }
    }

    if failures > 0 {
        eprintln!(
            "fscrypt: {} of {} target(s) still have a resident key; user data is NOT locked",
            failures,
            dirs.len()
        );
        return 1;
    }
    if custom_targets && master_key_path(o).exists() {
        println!(
            "fscrypt: master key left in place (custom target set; use the default list for a full lock)"
        );
    }
    println!(
        "fscrypt: lock complete ({evicted} evicted, {already} already locked, {plain} not encrypted)"
    );
    0
}

fn cmd_fscrypt(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    // `nilkeyd fscrypt lock` is the lock-time eviction path; the bare
    // `fscrypt` action applies the policy at unlock and needs a PIN.
    match o.positional.first().map(String::as_str) {
        Some("lock") => return cmd_fscrypt_lock(&o),
        Some(other) => {
            eprintln!(
                "error: unknown fscrypt action '{}' (only 'lock' is a subcommand; \
                 the default action applies the policy at unlock)",
                other
            );
            return 2;
        }
        None => {}
    }
    let pin = match resolve_pin(&o) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let master = match load_master_in_memory(&o, &pin) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    // Default: every user-data directory. `--dir` (repeatable) overrides it.
    let dirs = if o.dirs.is_empty() {
        default_fscrypt_dirs()
    } else {
        o.dirs.clone()
    };
    let failures = apply_fscrypt_dirs(&dirs, &master);
    if failures == 0 {
        0
    } else {
        eprintln!(
            "fscrypt: {} of {} target(s) not encrypted; existing plaintext remains \
             (a policy only protects files created after it is set)",
            failures,
            dirs.len()
        );
        1
    }
}

fn run_daemon() -> i32 {
    println!("[nilkeyd] fscrypt v2 Key Lifecycle Daemon started.");

    let record = default_record_path();
    let master = default_master_key_path();
    if is_unlocked(&record, &master) {
        println!("[nilkeyd] key record present and master key unlocked this boot");
        if let Ok(master_bytes) = load_master_from_file(&master) {
            // A daemon restart within an unlocked boot may re-apply; the
            // GET_POLICY check makes this idempotent and key-aware.
            let failures = apply_fscrypt_dirs(&default_fscrypt_dirs(), &master_bytes);
            if failures > 0 {
                eprintln!(
                    "[nilkeyd] {failures} fscrypt target(s) not encrypted; existing plaintext remains"
                );
            }
        }
    } else {
        println!("[nilkeyd] locked: no unwrapped master key for this boot");
    }

    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(SOCKET_PATH);
        if let Ok(listener) = UnixListener::bind(SOCKET_PATH) {
            let _ = nilsd::notify_ready("nilkeyd", Some(SOCKET_PATH));
            let policy = nilsd::auth::load_default_policy();
            for mut s in listener.incoming().flatten() {
                // C1: key-lifecycle queries are root-only by policy.
                if !nilsd::auth::authorize_stream(&policy, "keyd", &s) {
                    continue;
                }
                let mut buf = [0u8; 128];
                if let Ok(n) = s.read(&mut buf) {
                    if n >= 4 && buf[..4] == nilprotocol::PROTOCOL_MAGIC {
                        let mut cursor = std::io::Cursor::new(&buf[..n]);
                        if let Ok(frame) = nilprotocol::Frame::read_from(&mut cursor) {
                            let resp = nilkeyd::handle_ipc_request(
                                &frame,
                                &default_record_path(),
                                &default_master_key_path(),
                            );
                            let _ = resp.write_to(&mut s);
                            continue;
                        }
                    }
                    let cmd = String::from_utf8_lossy(&buf[..n]);
                    let cmd_trimmed = cmd.trim();
                    if cmd_trimmed.starts_with("GET_KEY") {
                        // GET_KEY MUST NOT emit the unwrapped master key: it
                        // is a high-value secret that is already wrapped in
                        // the key record. Only the device-secret fingerprint
                        // is safe to expose.
                        let record = default_record_path();
                        let fp = if is_unlocked(&record, &default_master_key_path()) {
                            read_record(&record)
                                .ok()
                                .map(|r| r.device_secret_fingerprint)
                        } else {
                            None
                        };
                        let _ = writeln!(s, "KEY_FP {}", fp.unwrap_or_else(|| "NONE".to_string()));
                    } else {
                        println!("[nilkeyd] Status Request: {}", cmd_trimmed);
                        if is_unlocked(&default_record_path(), &default_master_key_path()) {
                            let _ = s.write_all(b"KEY_UNLOCKED\n");
                        } else {
                            let _ = s.write_all(b"KEY_LOCKED\n");
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = nilsd::notify_ready("nilkeyd", None);
        println!("[nilkeyd] Simulated fscrypt v2 hardware key store ready.");
    }

    loop {
        thread::sleep(Duration::from_secs(60));
    }
}
