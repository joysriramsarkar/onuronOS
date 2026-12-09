// apps/appcheck — headless payload used to prove the native app path.
//
// It is packaged as a signed `.nilax`, installed by nilpkg and launched through
// nilrt. nilrt gives the app a pipe for stdio (never the console, which is a
// device node an app may not open) and relays its lines, so printing here is
// the report: the SELinux domain the app really runs in, the uid it was given,
// and that `/proc/self/exe` is the installed file under /data/app.

fn main() {
    let context = std::fs::read_to_string("/proc/self/attr/current")
        .unwrap_or_else(|e| format!("unknown ({e})"));
    let context = context.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    println!("APP: ctx={context}");

    #[cfg(unix)]
    {
        // SAFETY: getuid/getgid have no preconditions and cannot fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        println!("APP: uid={uid} gid={gid}");
    }

    match std::fs::read_link("/proc/self/exe") {
        Ok(path) => println!("APP: payload={}", path.display()),
        Err(e) => println!("APP: payload=unknown ({e})"),
    }

    println!("APP: done");
}
