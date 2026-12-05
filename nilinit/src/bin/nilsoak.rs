// nilinit/src/bin/nilsoak.rs — guest-side soak sampler (F3).
//
// Not a product daemon: nilinit starts it only when the kernel command line has
// `onuron.soak_secs=<n>`. It samples system-wide RSS, open descriptors and
// process count from `/proc`, prints machine-readable lines for the QEMU
// harness, then powers the guest off.
//
//   SOAK t=<elapsed_secs> rss_kb=<sum VmRSS> fds=<open fds> procs=<processes>
//   SOAK DONE
//
// The host-side bounds are deliberately loose for a short smoke run; a real
// leak shows up as monotonic growth over hours, which is what the 24h run is
// for.

#[cfg(target_os = "linux")]
fn main() {
    use std::fs;
    use std::io::Write;
    use std::thread;
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let duration: u64 = args
        .first()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60)
        .clamp(1, 172_800);
    let interval: u64 = args
        .get(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(5)
        .clamp(1, 3_600);

    let pids = || -> Vec<u32> {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                if let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    out.push(pid);
                }
            }
        }
        out
    };

    let sample = |pids: &[u32]| -> (u64, u64, u64) {
        let mut rss_kb = 0u64;
        let mut fds = 0u64;
        for pid in pids {
            if let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) {
                for line in status.lines() {
                    if let Some(rest) = line.strip_prefix("VmRSS:") {
                        if let Some(kb) = rest.split_whitespace().next() {
                            rss_kb += kb.parse::<u64>().unwrap_or(0);
                        }
                        break;
                    }
                }
            }
            if let Ok(dir) = fs::read_dir(format!("/proc/{pid}/fd")) {
                fds += dir.flatten().count() as u64;
            }
        }
        (rss_kb, fds, pids.len() as u64)
    };

    let start = Instant::now();
    let mut elapsed = 0u64;
    loop {
        let pids = pids();
        let (rss_kb, fds, procs) = sample(&pids);
        println!("SOAK t={elapsed} rss_kb={rss_kb} fds={fds} procs={procs}");
        let _ = std::io::stdout().flush();
        if elapsed >= duration {
            break;
        }
        thread::sleep(Duration::from_secs(interval));
        elapsed = start.elapsed().as_secs().min(duration);
    }
    println!("SOAK DONE");
    let _ = std::io::stdout().flush();

    // Give the serial console a moment to drain before the poweroff.
    thread::sleep(Duration::from_millis(200));
    unsafe {
        libc::reboot(libc::RB_POWER_OFF);
    }
    // If poweroff was refused (non-PID1 test invocation), a non-zero exit tells
    // the caller the run did not finish cleanly.
    eprintln!("nilsoak: poweroff failed");
    std::process::exit(1);
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("nilsoak: Linux-only (no /proc soak on this host)");
    std::process::exit(77);
}
