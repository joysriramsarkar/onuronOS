// runtime/nilrt/src/bin/nilrt-sandbox-helper.rs — dedicated sandbox spawner.
//
// `nilrt::lifecycle::launch_background` starts this helper with a JSON request
// and a report path. The helper is the process that unshares namespaces and
// mounts the sandbox, so the long-lived supervisor's own /proc, /tmp and /sys
// are untouched. It writes the app's host pid to the report path before waiting,
// then exits with the app's status.
//
// This binary must only be run by nilrt; it is not a user-facing tool.

#[cfg(target_os = "linux")]
fn main() {
    use std::path::PathBuf;

    use serde::Deserialize;

    #[derive(Deserialize)]
    struct HelperRequest {
        config: nilrt::sandbox::SandboxConfig,
        cmd: String,
        args: Vec<String>,
    }

    fn fail(message: &str) -> ! {
        eprintln!("[nilrt-sandbox-helper] {message}");
        std::process::exit(2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut request_path: Option<PathBuf> = None;
    let mut report_fd: Option<i32> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--request" if i + 1 < args.len() => {
                request_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--report-fd" if i + 1 < args.len() => {
                report_fd = args[i + 1].parse().ok();
                i += 2;
            }
            other => fail(&format!("unknown argument: {other}")),
        }
    }
    let request_path = request_path.unwrap_or_else(|| fail("missing --request"));
    let report_fd = report_fd.unwrap_or_else(|| fail("missing --report-fd"));

    // Keep the descriptor out of the app (the app is exec'd later); the
    // helper can still write it because CLOEXEC only acts on exec.
    unsafe {
        let flags = libc::fcntl(report_fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(report_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }

    let text = std::fs::read_to_string(&request_path)
        .unwrap_or_else(|e| fail(&format!("cannot read {}: {e}", request_path.display())));
    let request: HelperRequest = serde_json::from_str(&text)
        .unwrap_or_else(|e| fail(&format!("cannot parse the request: {e}")));

    let status = nilrt::sandbox::spawn_sandboxed_and_report(
        &request.config,
        &request.cmd,
        &request.args,
        |pid| {
            use std::io::Write as _;
            use std::os::fd::FromRawFd;
            // Takes ownership and closes the descriptor after the line.
            let mut out = unsafe { std::fs::File::from_raw_fd(report_fd) };
            writeln!(out, "{pid}")
        },
    )
    .unwrap_or_else(|e| fail(&format!("sandbox launch failed: {e}")));

    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("nilrt-sandbox-helper: Linux only");
    std::process::exit(77);
}
