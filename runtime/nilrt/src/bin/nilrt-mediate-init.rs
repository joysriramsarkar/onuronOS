// runtime/nilrt/src/bin/nilrt-mediate-init.rs — guest PID 1 for the
// permission-mediation QEMU runs (build/permission-mediation-test.py).
//
// Test scaffolding only (not shipped: mkinitramfs copies an explicit
// bins list). Mounts the basic filesystems, runs the permission_mediation
// test binary as guest root — the sandbox launches unshare namespaces +
// seccomp-notify, which an unprivileged dev host cannot do — prints
// MEDIATION_RC, powers off. Replaces the former C launcher so one
// source serves x86_64 and aarch64 guests.

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::main());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("nilrt-mediate-init: Linux only");
    std::process::exit(77);
}

#[cfg(target_os = "linux")]
mod linux {
    fn try_mount(src: &str, tgt: &str, fstype: &str) {
        let _ = std::fs::create_dir_all(tgt);
        match nix::mount::mount(
            Some(src),
            tgt,
            Some(fstype),
            nix::mount::MsFlags::empty(),
            None::<&str>,
        ) {
            Ok(()) => println!("MEDIATE-INIT mounted {fstype} on {tgt}"),
            Err(e) => println!("MEDIATE-INIT mount {fstype} on {tgt} FAILED: {e}"),
        }
    }

    pub fn main() -> i32 {
        println!("MEDIATE-INIT pid={} uid={}", std::process::id(), unsafe {
            libc::geteuid()
        });
        try_mount("proc", "/proc", "proc");
        try_mount("sysfs", "/sys", "sysfs");
        try_mount("devtmpfs", "/dev", "devtmpfs");
        let _ = std::fs::create_dir_all("/var/tmp");
        let _ = std::fs::create_dir_all("/tmp");

        let testbin = std::ffi::CString::new("/testbin/permission_mediation").unwrap();
        let args: Vec<std::ffi::CString> = [
            "/testbin/permission_mediation",
            "--test-threads=1",
            "--nocapture",
        ]
        .iter()
        .map(|s| std::ffi::CString::new(*s).unwrap())
        .collect();
        let envs: Vec<std::ffi::CString> = [
            "NILRT_MEDIATION_PROBE_SRC=/nilrt-permission-probe",
            "PATH=/usr/bin:/bin",
        ]
        .iter()
        .map(|s| std::ffi::CString::new(*s).unwrap())
        .collect();

        let rc = match unsafe { libc::fork() } {
            0 => {
                let _ = nix::unistd::execve(&testbin, &args, &envs);
                println!(
                    "MEDIATE-INIT exec FAILED: {}",
                    std::io::Error::last_os_error()
                );
                127
            }
            child if child > 0 => {
                use nix::sys::wait::{waitpid, WaitStatus};
                match waitpid(nix::unistd::Pid::from_raw(child), None) {
                    Ok(WaitStatus::Exited(_, code)) => code,
                    Ok(WaitStatus::Signaled(_, sig, _)) => 128 + sig as i32,
                    Ok(_) => 1,
                    Err(e) => {
                        println!("MEDIATE-INIT waitpid FAILED: {e}");
                        1
                    }
                }
            }
            _ => {
                println!(
                    "MEDIATE-INIT fork FAILED: {}",
                    std::io::Error::last_os_error()
                );
                1
            }
        };
        println!("MEDIATION_RC={rc}");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        unsafe {
            libc::sync();
            libc::reboot(libc::RB_POWER_OFF);
        }
        rc
    }
}
