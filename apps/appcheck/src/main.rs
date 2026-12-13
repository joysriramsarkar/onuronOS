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

    // Broker probe (ADR-0044): with `--power`, ask powerd through the typed
    // nilpower client. The strict accessor is used on purpose: the infallible
    // one would hide a broker denial behind a simulated payload. A granted
    // launch prints `APP POWER: ok ...`; an ungranted one prints
    // `APP POWER: denied ...` -- both are the honest outcomes the boot gate
    // asserts.
    if std::env::args().any(|a| a == "--power") {
        #[cfg(unix)]
        match nilpower::PowerClient::try_battery_info() {
            Ok(info) => println!(
                "APP POWER: ok simulated={} capacity={} status={}",
                info.is_simulated, info.capacity, info.status
            ),
            Err(e) => println!("APP POWER: denied {e}"),
        }
        #[cfg(not(unix))]
        println!("APP POWER: denied non-unix platform");
    }

    // Broker probe, second row (ADR-0044 amendment): with `--net`, ask netd
    // for the current network state through the typed nilnet client. Strict
    // accessor again -- a granted launch prints `APP NET: ok ...`, an
    // ungranted one `APP NET: denied ...`.
    if std::env::args().any(|a| a == "--net") {
        #[cfg(unix)]
        match nilnet::NetClient::try_state() {
            Ok(state) => println!(
                "APP NET: ok simulated={} connected={} iface={:?} type={:?}",
                state.is_simulated,
                state.is_connected,
                state.active_interface,
                state.connection_type
            ),
            Err(e) => println!("APP NET: denied {e}"),
        }
        #[cfg(not(unix))]
        println!("APP NET: denied non-unix platform");
    }

    // Broker probe, third row (ADR-0044 amendment 2): with `--notify`,
    // post a notification through notifyd's strict socket-only client.
    // The app deliberately claims app="system": the daemon must override
    // it with the grant-file identity (`org.onuron.appcheck`), which the
    // boot gate asserts from notifyd's own banner line. The strict client
    // never writes the local store itself, so a denial cannot forge one.
    if std::env::args().any(|a| a == "--notify") {
        #[cfg(unix)]
        match nilnotify::NotificationClient::try_post(
            "system",
            "Broker probe",
            "notify.post broker check",
        ) {
            Ok(()) => println!("APP NOTIFY: ok"),
            Err(e) => println!("APP NOTIFY: denied {e}"),
        }
        #[cfg(not(unix))]
        println!("APP NOTIFY: denied non-unix platform");
    }

    // Broker probe, fourth row (ADR-0044 amendment 3): with `--dns`,
    // resolve localhost through dnsd's strict client. Broker peers may
    // resolve but not insert cache entries (enforced daemon-side); a
    // granted launch prints `APP DNS: ok ...`, an ungranted one
    // `APP DNS: denied ...`.
    if std::env::args().any(|a| a == "--dns") {
        #[cfg(unix)]
        match nildns::DnsClient::try_resolve("localhost") {
            Ok(result) => println!("APP DNS: ok found={} ip={:?}", result.found, result.ip),
            Err(e) => println!("APP DNS: denied {e}"),
        }
        #[cfg(not(unix))]
        println!("APP DNS: denied non-unix platform");
    }

    // Broker probe, fifth row (ADR-0044 amendment 4): with `--media`,
    // query the media catalog through mediad's strict client. Broker
    // peers may query but not rescan (enforced daemon-side); a granted
    // launch prints `APP MEDIA: ok ...`, an ungranted one
    // `APP MEDIA: denied ...`.
    if std::env::args().any(|a| a == "--media") {
        #[cfg(unix)]
        match nilmedia::MediaClient::try_query(None, None) {
            Ok(result) => println!("APP MEDIA: ok items={}", result.items.len()),
            Err(e) => println!("APP MEDIA: denied {e}"),
        }
        #[cfg(not(unix))]
        println!("APP MEDIA: denied non-unix platform");
    }

    // Broker probe, sixth row (ADR-0044 amendment 5): with `--perf`,
    // read nilperf's system aggregates through its strict client.
    // Broker peers get CPU load/frame pacing but no launch history
    // and cannot record events (enforced daemon-side); a granted
    // launch prints `APP PERF: ok ...`, an ungranted one
    // `APP PERF: denied ...`.
    if std::env::args().any(|a| a == "--perf") {
        #[cfg(unix)]
        match nilperf_client::PerfClient::try_snapshot() {
            Ok(snap) => println!(
                "APP PERF: ok launches={} cpu_load={:.2}",
                snap.recent_launches.len(),
                snap.cpu_load.load_1m
            ),
            Err(e) => println!("APP PERF: denied {e}"),
        }
        #[cfg(not(unix))]
        println!("APP PERF: denied non-unix platform");
    }

    println!("APP: done");
}
