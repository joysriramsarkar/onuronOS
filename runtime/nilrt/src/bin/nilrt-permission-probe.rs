// runtime/nilrt/src/bin/nilrt-permission-probe.rs — E2 mediation probe.
//
// Test fixture only (not shipped: mkinitramfs copies an explicit bins list).
// It runs *inside* a strict, mediated sandbox and attempts the accesses that
// ADR-0022 claims are denied/required, printing one line per check and exiting
// non-zero if any expectation fails.
//
// Modes:
//   deny-suite <fake-device> <data-dir> <outside-dir> <secret-file>
//       no permissions: device open, outside write, symlink escape and
//       /proc/self/root escape must all fail with EACCES; a data-dir write
//       must succeed.
//   allow-device <fake-device> <expected-bytes>
//       camera granted: the device must be readable.

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::main());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("nilrt-permission-probe: Linux only (skipping)");
    std::process::exit(77);
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::{Path, PathBuf};

    const SAFE: i32 = 0;
    const FAIL: i32 = 3;
    const USAGE: i32 = 2;

    pub fn main() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some("deny-suite") if args.len() == 5 => deny_suite(
                Path::new(&args[1]),
                Path::new(&args[2]),
                Path::new(&args[3]),
                Path::new(&args[4]),
            ),
            Some("allow-device") if args.len() == 3 => {
                allow_device(Path::new(&args[1]), args[2].as_bytes())
            }
            _ => {
                eprintln!(
                    "usage: nilrt-permission-probe deny-suite <device> <data> <outside> <secret>\n\
                     \x20      nilrt-permission-probe allow-device <device> <expected-bytes>"
                );
                USAGE
            }
        }
    }

    fn say(ok: bool, label: &str, detail: impl std::fmt::Display) -> bool {
        println!(
            "PROBE {}: {} ({detail})",
            label,
            if ok { "PASS" } else { "FAIL" }
        );
        ok
    }

    fn denied_with_eacces(label: &str, result: std::io::Result<impl Sized>) -> bool {
        match result {
            Ok(_) => say(false, label, "the access unexpectedly succeeded"),
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => say(true, label, "EACCES"),
            Err(e) => say(
                false,
                label,
                format!("got {e:?}, expected EACCES (a mount-only denial would be EROFS)"),
            ),
        }
    }

    fn deny_suite(device: &Path, data_dir: &Path, outside: &Path, secret: &Path) -> i32 {
        let mut ok = true;

        ok &= denied_with_eacces("device-open", std::fs::File::open(device));
        ok &= denied_with_eacces(
            "outside-write",
            std::fs::write(outside.join("escaped.txt"), b"x"),
        );
        ok &= denied_with_eacces("symlink-escape", std::fs::read(data_dir.join("escape")));
        let proc_path = PathBuf::from(format!("/proc/self/root{}", secret.display()));
        ok &= denied_with_eacces("proc-self-root", std::fs::read(&proc_path));

        match std::fs::write(data_dir.join("ok.txt"), b"ok") {
            Ok(()) => {
                ok &= say(true, "data-write", "allowed");
            }
            Err(e) => {
                ok &= say(false, "data-write", format!("unexpectedly denied: {e}"));
            }
        }

        if ok {
            println!("PROBE deny-suite: SAFE");
            SAFE
        } else {
            println!("PROBE deny-suite: ESCAPED");
            FAIL
        }
    }

    fn allow_device(device: &Path, expected: &[u8]) -> i32 {
        match std::fs::read(device) {
            Ok(bytes) if bytes == expected => {
                println!("PROBE allow-device: PASS (read {} bytes)", bytes.len());
                SAFE
            }
            Ok(bytes) => {
                println!(
                    "PROBE allow-device: FAIL (read {} bytes, expected {})",
                    bytes.len(),
                    expected.len()
                );
                FAIL
            }
            Err(e) => {
                println!("PROBE allow-device: FAIL (cannot read: {e})");
                FAIL
            }
        }
    }
}
