// nilsim/src/nilsend.rs — Terminal bridge to the NilLang Matrix sender.
//
// Three layers meet here, and each keeps its own job:
//
//   apps/nilsend/src/main.nil   the app: UI + `@Native` declaration, no I/O
//   runtime/nillang             parse, bytecode, VM, capability + binding gate
//   runtime/nilmsg              Matrix: login, joined rooms, send
//   pkg/nilpkg + runtime/nilrt  pack, sign, install, verify, resolve the exec
//
// The host half lives here: it grants the capability, registers the one
// binding, and never fabricates a result. ADR-0014 owns the capability
// boundary; ADR-0015 owns packaging/session decisions.
//
// Destination policy: a send may only go to the room the host is configured
// for (session/env/CLI). The app names a room in its state, but a different
// room is refused, so a `.nil` app cannot redirect the token elsewhere.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use crate::{COLOR_AMBER, COLOR_CYAN, COLOR_GREEN, COLOR_RED, COLOR_TEXT_MED};

/// App / package identity.
pub const APP_ID: &str = "org.onuron.nilsend";
pub const APP_VERSION: &str = "1.0.0";
pub const APP_TITLE: &str = "NilSend";

/// The app's manifest fragment: the permissions the package declares are the
/// single source of truth for what the host may grant. A `.nil` file declares
/// *what* host operation it wants; the manifest decides *whether* the
/// capability behind it is granted (ADR-0014).
pub const APP_MANIFEST: &str = include_str!("../../apps/nilsend/manifest.json");

#[derive(Debug, Clone, serde::Deserialize)]
pub struct AppManifest {
    pub name: String,
    pub app_id: String,
    pub version: String,
    pub permissions: Vec<String>,
}

pub fn app_manifest() -> Result<AppManifest, String> {
    serde_json::from_str(APP_MANIFEST).map_err(|e| format!("app manifest পড়া যায়নি: {e}"))
}

/// The app source is embedded so `nilsend` works from any working directory;
/// `ONURON_NILSEND_SRC` can point at a file on disk for development.
pub const EMBEDDED_SOURCE: &str = include_str!("../../apps/nilsend/src/main.nil");
pub const ENV_SOURCE: &str = "ONURON_NILSEND_SRC";

/// Password for `nilsend login <user>` without putting it in the history.
pub const ENV_PASSWORD: &str = "ONURON_MATRIX_PASSWORD";

const NET_TIMEOUT: Duration = Duration::from_secs(10);

/// Result of one terminal command: either the lines are ready, or the work was
/// handed to a worker thread and will arrive later (the UI loop polls it).
pub enum Outcome {
    Immediate(Vec<(String, u32)>),
    Pending {
        ack: Vec<(String, u32)>,
        rx: Receiver<Vec<(String, u32)>>,
    },
}

// ─── Paths inside the simulated storage root ────────────────────────────────

fn apps_dir(storage_root: &Path) -> PathBuf {
    storage_root.join("var").join("apps")
}

fn keys_dir(storage_root: &Path) -> PathBuf {
    storage_root.join("var").join("keys")
}

fn packages_dir(storage_root: &Path) -> PathBuf {
    storage_root.join("var").join("packages")
}

fn session_path(storage_root: &Path) -> PathBuf {
    storage_root.join("etc").join("nilmsg-session.json")
}

/// Windows returns extended-length paths (`\\?\C:\...`) once canonicalized;
/// they are correct but unreadable in a terminal line.
fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .map(|rest| rest.to_string())
        .unwrap_or(text)
}

// ─── Running the app ────────────────────────────────────────────────────────

fn app_source() -> Result<String, String> {
    match std::env::var(ENV_SOURCE) {
        Ok(path) if !path.trim().is_empty() => {
            std::fs::read_to_string(path.trim()).map_err(|e| format!("{ENV_SOURCE} পড়া যায়নি ({e})"))
        }
        _ => Ok(EMBEDDED_SOURCE.to_string()),
    }
}

/// Loads the bytecode, grants exactly `permissions`, binds `matrix.send` and
/// invokes the app's `send` operation.
fn run_package_bytes<I>(
    bytes: &[u8],
    permissions: I,
    room: &str,
    text: &str,
    config: Result<nilmsg::MatrixConfig, String>,
) -> Result<String, String>
where
    I: IntoIterator<Item = String>,
{
    let mut vm = nillang::load_package(bytes)?;
    for capability in permissions {
        vm.grant_capability(&capability);
    }
    vm.update_state("room", room);
    vm.update_state("text", text);
    vm.update_state("status", "প্রেরণ চলছে…");

    let mut registry = nillang::NativeRegistry::new();
    match config {
        Ok(cfg) => {
            let client = nilmsg::MatrixClient::new(cfg.clone()).with_timeout(NET_TIMEOUT);
            let allowed_room = cfg.room_id.clone();
            registry.register("matrix.send", move |args| {
                let requested = args.first().map(|s| s.trim()).unwrap_or("");
                if !requested.is_empty() && requested != allowed_room {
                    return Err(format!(
                        "DestinationDenied: এই হোস্ট শুধু '{allowed_room}' রুমে পাঠাতে দেয়"
                    ));
                }
                let body = args.get(1).cloned().unwrap_or_default();
                client
                    .send_text(&body)
                    .map(|sent| format!("[OK] পাঠানো হয়েছে · event {}", sent.event_id))
            });
        }
        Err(reason) => {
            registry.register("matrix.send", move |_args| Err(reason.clone()));
        }
    }
    vm.natives = registry;

    // The VM writes the outcome into `status` too; the terminal shows the same
    // string it returns.
    vm.invoke_native("send")
}

/// Runs the in-tree source. Kept explicit so tests can drive the unconfigured
/// path without touching the process environment.
pub fn run_app(
    source: &str,
    room: &str,
    text: &str,
    config: Result<nilmsg::MatrixConfig, String>,
) -> Result<String, String> {
    let bytes = nillang::compile_source(source, APP_ID)?;
    run_package_bytes(&bytes, ["network".to_string()], room, text, config)
}

// ─── Packaging: build → install → run the signed package ────────────────────

#[cfg(unix)]
fn owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn owner_only(_path: &Path) {}

/// The development signing key: created on first `build`, reused afterwards,
/// and its public key written into the trust store nilpkg checks.
fn ensure_dev_key(key_dir: &Path) -> Result<nilpkg::Ed25519SigningKey, String> {
    let key_path = key_dir.join("nilpkg-dev.key");
    let trusted = key_dir.join("trusted").join("developer.pub");

    if let Ok(text) = std::fs::read_to_string(&key_path) {
        let bytes = hex::decode(text.trim()).map_err(|e| format!("dev key পড়া যায়নি: {e}"))?;
        let key = nilpkg::signing_key_from_bytes(&bytes)?;
        if let Some(parent) = trusted.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("trust ফোল্ডার তৈরি ব্যর্থ: {e}"))?;
        }
        std::fs::write(&trusted, hex::encode(nilpkg::verifying_key_bytes(&key)))
            .map_err(|e| format!("trust key লিখতে ব্যর্থ: {e}"))?;
        return Ok(key);
    }

    let (key, _verifying) = nilpkg::generate_keypair();
    std::fs::create_dir_all(key_dir).map_err(|e| format!("key ফোল্ডার তৈরি ব্যর্থ: {e}"))?;
    std::fs::write(&key_path, hex::encode(key.to_bytes()))
        .map_err(|e| format!("dev key লিখতে ব্যর্থ: {e}"))?;
    owner_only(&key_path);
    if let Some(parent) = trusted.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("trust ফোল্ডার তৈরি ব্যর্থ: {e}"))?;
    }
    std::fs::write(&trusted, hex::encode(nilpkg::verifying_key_bytes(&key)))
        .map_err(|e| format!("trust key লিখতে ব্যর্থ: {e}"))?;
    Ok(key)
}

/// Compiles the NilLang app and produces a signed `.nilax` package.
pub fn build_package(storage_root: &Path) -> Result<(PathBuf, nilpkg::Manifest), String> {
    let source = app_source()?;
    let bytecode = nillang::compile_source(&source, APP_ID)?;
    let packages = packages_dir(storage_root);
    std::fs::create_dir_all(&packages).map_err(|e| format!("packages ফোল্ডার তৈরি ব্যর্থ: {e}"))?;

    let nib_path = packages.join(format!("{APP_ID}.nib"));
    std::fs::write(&nib_path, &bytecode).map_err(|e| format!("bytecode লিখতে ব্যর্থ: {e}"))?;

    let key = ensure_dev_key(&keys_dir(storage_root))?;
    let out_path = packages.join(format!("{APP_ID}.nilax"));
    let manifest = nilpkg::pack_package(
        APP_ID,
        APP_TITLE,
        APP_VERSION,
        "NilLang Matrix sender",
        app_manifest()?.permissions,
        &nib_path,
        &out_path,
        &key,
    )?;
    Ok((out_path, manifest))
}

/// Installs the built package into the simulated app root and verifies it.
pub fn install_package(storage_root: &Path) -> Result<nilpkg::Manifest, String> {
    let package = packages_dir(storage_root).join(format!("{APP_ID}.nilax"));
    if !package.is_file() {
        return Err("প্যাকেজ নেই — আগে `nilsend build` চালান".to_string());
    }
    let app_root = apps_dir(storage_root);
    let key_dir = keys_dir(storage_root);
    let installed_dir = app_root.join(APP_ID);

    if installed_dir.is_dir() {
        nilpkg::verify_installed(APP_ID, &app_root, &key_dir)?;
        let (manifest, _) = nilpkg::read_package(&installed_dir)?;
        return Ok(manifest);
    }

    nilpkg::install_local(&package, &app_root, &key_dir)?;
    nilpkg::verify_installed(APP_ID, &app_root, &key_dir)?;
    let (manifest, _) = nilpkg::read_package(&installed_dir)?;
    Ok(manifest)
}

/// Reads and verifies the installed package.
pub fn installed_manifest(storage_root: &Path) -> Result<nilpkg::Manifest, String> {
    let app_root = apps_dir(storage_root);
    let installed_dir = app_root.join(APP_ID);
    if !installed_dir.is_dir() {
        return Err("ইনস্টল করা নেই — আগে `nilsend install` চালান".to_string());
    }
    nilpkg::verify_installed(APP_ID, &app_root, &keys_dir(storage_root))?;
    let (manifest, _) = nilpkg::read_package(&installed_dir)?;
    Ok(manifest)
}

/// Runs the installed, signature-verified package with the permissions the
/// signed manifest declares (nilrt's resolver locates the executable).
///
/// Honest limit: the kernel sandbox (namespaces/seccomp) is nilrt's Linux
/// launch path; the simulator host runs the VM in-process after the same
/// signature/permission gate. See ADR-0015.
pub fn run_installed(
    storage_root: &Path,
    room: &str,
    text: &str,
    config: Result<nilmsg::MatrixConfig, String>,
) -> Result<String, String> {
    let manifest = installed_manifest(storage_root)?;
    let _exe = nilrt::lifecycle::resolve_executable(&apps_dir(storage_root), APP_ID)?;
    let (_manifest, payload) = nilpkg::read_package(&apps_dir(storage_root).join(APP_ID))?;
    run_package_bytes(&payload, manifest.permissions, room, text, config)
}

// ─── Session / configuration resolution ─────────────────────────────────────

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// A saved session wins over environment variables; the room can come from the
/// command line, then the session, then `ONURON_MATRIX_ROOM`.
fn resolve_config(
    storage_root: &Path,
    cli_room: Option<&str>,
) -> Result<(nilmsg::MatrixConfig, Option<nilmsg::Session>), String> {
    if let Ok(session) = nilmsg::Session::load(&session_path(storage_root)) {
        let room = cli_room
            .map(|room| room.trim().to_string())
            .filter(|room| !room.is_empty())
            .or_else(|| Some(session.room_id.clone()).filter(|room| !room.is_empty()))
            .or_else(|| env_value(nilmsg::ENV_ROOM))
            .unwrap_or_default();
        let config =
            nilmsg::MatrixConfig::from_values(&session.homeserver, &session.access_token, &room)?;
        return Ok((config, Some(session)));
    }

    let config = nilmsg::MatrixConfig::from_values(
        env_value(nilmsg::ENV_HOMESERVER)
            .unwrap_or_default()
            .as_str(),
        env_value(nilmsg::ENV_TOKEN).unwrap_or_default().as_str(),
        cli_room
            .map(|room| room.to_string())
            .or_else(|| env_value(nilmsg::ENV_ROOM))
            .unwrap_or_default()
            .as_str(),
    )?;
    Ok((config, None))
}

fn session_hint() -> String {
    "কনফিগার: `nilsend login <user>` অথবা ONURON_MATRIX_HOMESERVER / ONURON_MATRIX_TOKEN / ONURON_MATRIX_ROOM".to_string()
}

// ─── Terminal command surface ───────────────────────────────────────────────

fn usage() -> Vec<(String, u32)> {
    vec![
        (
            "nilsend — NilLang অ্যাপ (org.onuron.nilsend) দিয়ে Matrix-এ পাঠান".into(),
            COLOR_CYAN,
        ),
        (
            "  nilsend <বার্তা…>                পাঠান (সেশন/ONURON_MATRIX_ROOM-এর রুমে)".into(),
            COLOR_TEXT_MED,
        ),
        (
            "  nilsend <!room:server> <বার্তা…>  নির্দিষ্ট রুমে পাঠান".into(),
            COLOR_TEXT_MED,
        ),
        (
            "  nilsend login <user> [password]  লগইন (পাসওয়ার্ড বাদ দিলে ONURON_MATRIX_PASSWORD)"
                .into(),
            COLOR_TEXT_MED,
        ),
        ("  nilsend rooms | whoami | logout".into(), COLOR_TEXT_MED),
        (
            "  nilsend use <!room:server>       ডিফল্ট রুম সেট করুন".into(),
            COLOR_TEXT_MED,
        ),
        (
            "  nilsend build | install | info   signed .nilax তৈরি / ইনস্টল / যাচাই".into(),
            COLOR_TEXT_MED,
        ),
        (
            "  nilsend run <বার্তা…>            ইনস্টল করা প্যাকেজ থেকেই পাঠান".into(),
            COLOR_TEXT_MED,
        ),
        ("  nilsend help".into(), COLOR_TEXT_MED),
        (
            "লগইন/রুম/পাঠানো নেটওয়ার্কে যায় বলে ব্যাকগ্রাউন্ডে চলে; ফল টার্মিনালে ফিরে আসে।".into(),
            COLOR_AMBER,
        ),
    ]
}

/// Splits `[!room] message`. A room id is only recognised as the first token
/// when it looks like one, so a plain message is never mistaken for a target.
fn split_room(rest: &str) -> (Option<String>, String) {
    let rest = rest.trim();
    match rest.split_once(char::is_whitespace) {
        Some((first, tail)) if first.starts_with('!') || first.starts_with('#') => {
            (Some(first.to_string()), tail.trim().to_string())
        }
        _ => (None, rest.to_string()),
    }
}

fn spawn<F>(ack: Vec<(String, u32)>, work: F) -> Outcome
where
    F: FnOnce() -> Vec<(String, u32)> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    Outcome::Pending { ack, rx }
}

fn send_command(storage_root: &Path, cli_room: Option<String>, text: String) -> Outcome {
    if text.trim().is_empty() {
        let mut lines = usage();
        lines.push(("খালি বার্তা পাঠানো হবে না".into(), COLOR_RED));
        return Outcome::Immediate(lines);
    }
    let storage = storage_root.to_path_buf();
    let ack = vec![(
        format!(
            "নীলাং অ্যাপ: NilSend · {}",
            if apps_dir(storage_root).join(APP_ID).is_dir() {
                "ইনস্টল করা প্যাকেজ"
            } else {
                "সোর্স (install করা নেই)"
            }
        ),
        COLOR_TEXT_MED,
    )];
    spawn(ack, move || {
        let config = resolve_config(&storage, cli_room.as_deref());
        let (config, session) = match config {
            Ok(pair) => pair,
            Err(reason) => {
                return vec![
                    (format!("[FAIL] {reason}"), COLOR_RED),
                    (session_hint(), COLOR_AMBER),
                ]
            }
        };
        let room = config.room_id.clone();
        let mut lines = vec![(format!("  গন্তব্য: {room}"), COLOR_TEXT_MED)];

        let result = if apps_dir(&storage).join(APP_ID).is_dir() {
            run_installed(&storage, &room, &text, Ok(config))
        } else {
            match app_source() {
                Ok(source) => run_app(&source, &room, &text, Ok(config)),
                Err(reason) => Err(reason),
            }
        };

        match result {
            Ok(status) => {
                lines.push((status, COLOR_GREEN));
                if let Some(mut session) = session {
                    if session.room_id != room {
                        session.room_id = room;
                        let _ = session.save(&session_path(&storage));
                    }
                }
            }
            Err(reason) => {
                lines.push((format!("[FAIL] {reason}"), COLOR_RED));
                lines.push((session_hint(), COLOR_AMBER));
            }
        }
        lines
    })
}

fn login_command(storage_root: &Path, rest: &str) -> Outcome {
    let args: Vec<&str> = rest.split_whitespace().skip(1).collect();
    let Some(user) = args.first().map(|value| value.to_string()) else {
        return Outcome::Immediate(vec![(
            "ব্যবহার: nilsend login <user> [password]".into(),
            COLOR_RED,
        )]);
    };
    let password_from_args = args.get(1).map(|value| value.to_string());
    let password = password_from_args
        .clone()
        .or_else(|| env_value(ENV_PASSWORD));
    let Some(password) = password else {
        return Outcome::Immediate(vec![(
            format!("পাসওয়ার্ড দিন: `nilsend login {user} <password>` অথবা {ENV_PASSWORD} সেট করুন"),
            COLOR_RED,
        )]);
    };

    let homeserver = env_value(nilmsg::ENV_HOMESERVER)
        .or_else(|| {
            nilmsg::Session::load(&session_path(storage_root))
                .ok()
                .map(|session| session.homeserver)
        })
        .unwrap_or_default();
    if homeserver.is_empty() {
        return Outcome::Immediate(vec![(
            format!(
                "{} সেট করা নেই (যেমন https://matrix.org)",
                nilmsg::ENV_HOMESERVER
            ),
            COLOR_RED,
        )]);
    }

    let mut ack = vec![(format!("লগইন হচ্ছে: {user} @ {homeserver}"), COLOR_TEXT_MED)];
    if password_from_args.is_some() {
        ack.push((
            "সতর্কতা: পাসওয়ার্ড আর্গুমেন্ট প্রসেস-কমান্ডলাইনে থাকে; ONURON_MATRIX_PASSWORD বেশি নিরাপদ".into(),
            COLOR_AMBER,
        ));
    }
    let storage = storage_root.to_path_buf();
    spawn(ack, move || {
        match nilmsg::login_password_with_timeout(&homeserver, &user, &password, NET_TIMEOUT) {
            Ok(mut session) => {
                if let Some(room) = env_value(nilmsg::ENV_ROOM) {
                    session.room_id = room;
                }
                let mut lines = vec![
                    (format!("[OK] লগইন সম্পন্ন: {}", session.user_id), COLOR_GREEN),
                    (
                        format!("  homeserver: {}", session.homeserver),
                        COLOR_TEXT_MED,
                    ),
                ];
                if !session.room_id.is_empty() {
                    lines.push((format!("  ডিফল্ট রুম: {}", session.room_id), COLOR_TEXT_MED));
                }
                match session.save(&session_path(&storage)) {
                    Ok(()) => lines.push((
                        format!("  সেশন সংরক্ষিত: {}", display_path(&session_path(&storage))),
                        COLOR_TEXT_MED,
                    )),
                    Err(err) => lines.push((format!("[FAIL] {err}"), COLOR_RED)),
                }
                lines
            }
            Err(reason) => vec![(format!("[FAIL] {reason}"), COLOR_RED)],
        }
    })
}

fn rooms_command(storage_root: &Path) -> Outcome {
    let path = session_path(storage_root);
    match nilmsg::Session::load(&path) {
        Ok(session) => {
            let current = session.room_id.clone();
            spawn(
                vec![("জয়েন করা রুম আনা হচ্ছে…".into(), COLOR_TEXT_MED)],
                move || match nilmsg::joined_rooms_with_timeout(
                    &session.homeserver,
                    &session.access_token,
                    NET_TIMEOUT,
                ) {
                    Ok(rooms) if rooms.is_empty() => {
                        vec![("কোনো রুমে জয়েন করা নেই".into(), COLOR_AMBER)]
                    }
                    Ok(rooms) => {
                        let mut lines = vec![(format!("{}টি রুম:", rooms.len()), COLOR_CYAN)];
                        for room in rooms {
                            let marker = if room == current { "*" } else { " " };
                            lines.push((format!(" {marker} {room}"), COLOR_TEXT_MED));
                        }
                        lines
                    }
                    Err(reason) => vec![(format!("[FAIL] {reason}"), COLOR_RED)],
                },
            )
        }
        Err(reason) => Outcome::Immediate(vec![
            (format!("[FAIL] {reason}"), COLOR_RED),
            (session_hint(), COLOR_AMBER),
        ]),
    }
}

fn use_command(storage_root: &Path, rest: &str) -> Outcome {
    let room = rest.split_whitespace().nth(1).unwrap_or("").to_string();
    if !room.starts_with('!') && !room.starts_with('#') {
        return Outcome::Immediate(vec![(
            "ব্যবহার: nilsend use <!room:server>".into(),
            COLOR_RED,
        )]);
    }
    let path = session_path(storage_root);
    match nilmsg::Session::load(&path) {
        Ok(mut session) => {
            session.room_id = room.clone();
            match session.save(&path) {
                Ok(()) => Outcome::Immediate(vec![(format!("[OK] ডিফল্ট রুম: {room}"), COLOR_GREEN)]),
                Err(reason) => Outcome::Immediate(vec![(format!("[FAIL] {reason}"), COLOR_RED)]),
            }
        }
        Err(reason) => Outcome::Immediate(vec![
            (format!("[FAIL] {reason}"), COLOR_RED),
            (session_hint(), COLOR_AMBER),
        ]),
    }
}

fn whoami_command(storage_root: &Path) -> Outcome {
    match nilmsg::Session::load(&session_path(storage_root)) {
        Ok(session) => {
            let mut lines = vec![
                (format!("user: {}", session.user_id), COLOR_GREEN),
                (
                    format!("homeserver: {}", session.homeserver),
                    COLOR_TEXT_MED,
                ),
            ];
            if !session.device_id.is_empty() {
                lines.push((format!("device: {}", session.device_id), COLOR_TEXT_MED));
            }
            if !session.room_id.is_empty() {
                lines.push((format!("room: {}", session.room_id), COLOR_TEXT_MED));
            }
            Outcome::Immediate(lines)
        }
        Err(reason) => Outcome::Immediate(vec![
            (format!("[FAIL] {reason}"), COLOR_RED),
            (session_hint(), COLOR_AMBER),
        ]),
    }
}

fn build_command(storage_root: &Path) -> Outcome {
    match build_package(storage_root) {
        Ok((path, manifest)) => Outcome::Immediate(vec![
            (
                format!("[OK] প্যাকেজ তৈরি: {}", display_path(&path)),
                COLOR_GREEN,
            ),
            (
                format!(
                    "  {} v{} · exec {} · {:?} · {} বাইট",
                    manifest.app_id,
                    manifest.version,
                    manifest.exec,
                    manifest.permissions,
                    manifest.size_bytes
                ),
                COLOR_TEXT_MED,
            ),
        ]),
        Err(reason) => Outcome::Immediate(vec![(format!("[FAIL] {reason}"), COLOR_RED)]),
    }
}

fn install_command(storage_root: &Path) -> Outcome {
    match install_package(storage_root) {
        Ok(manifest) => Outcome::Immediate(vec![
            (
                format!(
                    "[OK] ইনস্টল ও যাচাই সম্পন্ন: {} v{}",
                    manifest.app_id, manifest.version
                ),
                COLOR_GREEN,
            ),
            (
                format!(
                    "  অনুমতি: {:?} · অবস্থান: {}",
                    manifest.permissions,
                    display_path(&apps_dir(storage_root).join(APP_ID))
                ),
                COLOR_TEXT_MED,
            ),
        ]),
        Err(reason) => Outcome::Immediate(vec![(format!("[FAIL] {reason}"), COLOR_RED)]),
    }
}

fn info_command(storage_root: &Path) -> Outcome {
    match installed_manifest(storage_root) {
        Ok(manifest) => Outcome::Immediate(vec![
            (
                format!("{} v{} — স্বাক্ষর যাচাই ✓", manifest.app_id, manifest.version),
                COLOR_GREEN,
            ),
            (format!("  নাম: {}", manifest.name), COLOR_TEXT_MED),
            (
                format!(
                    "  অনুমতি: {:?} · arch {} · {} বাইট",
                    manifest.permissions, manifest.arch, manifest.size_bytes
                ),
                COLOR_TEXT_MED,
            ),
            (
                format!(
                    "  প্যাকেজ: {}",
                    display_path(&packages_dir(storage_root).join(format!("{APP_ID}.nilax")))
                ),
                COLOR_TEXT_MED,
            ),
        ]),
        Err(reason) => Outcome::Immediate(vec![(format!("[FAIL] {reason}"), COLOR_RED)]),
    }
}

fn logout_command(storage_root: &Path) -> Outcome {
    match nilmsg::Session::clear(&session_path(storage_root)) {
        Ok(()) => Outcome::Immediate(vec![("[OK] সেশন মুছে ফেলা হয়েছে".into(), COLOR_GREEN)]),
        Err(reason) => Outcome::Immediate(vec![(format!("[FAIL] {reason}"), COLOR_RED)]),
    }
}

/// Executes a `nilsend ...` line typed into the simulator terminal.
pub fn run_terminal(raw: &str, storage_root: &Path) -> Outcome {
    let rest = raw.trim().strip_prefix("nilsend").unwrap_or("").trim();
    if rest.is_empty() || matches!(rest, "help" | "-h" | "--help") {
        return Outcome::Immediate(usage());
    }
    let head = rest.split_whitespace().next().unwrap_or("");
    match head {
        "login" => login_command(storage_root, rest),
        "logout" => logout_command(storage_root),
        "whoami" => whoami_command(storage_root),
        "rooms" => rooms_command(storage_root),
        "use" => use_command(storage_root, rest),
        "build" => build_command(storage_root),
        "install" => install_command(storage_root),
        "info" => info_command(storage_root),
        "run" => {
            let (room, text) = split_room(rest.strip_prefix("run").unwrap_or(""));
            send_command(storage_root, room, text)
        }
        _ => {
            let (room, text) = split_room(rest);
            send_command(storage_root, room, text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn spawn_matrix_server(event_id: &'static str) -> (u16, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = sock.read(&mut buf).expect("read");
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..split]).to_string();
                    let len = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            if name.eq_ignore_ascii_case("content-length") {
                                value.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    while raw.len() < split + 4 + len {
                        let n = sock.read(&mut buf).expect("read body");
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let body = String::from_utf8_lossy(&raw[split + 4..]).to_string();
                    let reply = format!("{{\"event_id\":\"{event_id}\"}}");
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = sock.write_all(response.as_bytes());
                    return body;
                }
            }
            String::new()
        });
        (port, handle)
    }

    fn config_for_local(port: u16, room: &str) -> nilmsg::MatrixConfig {
        nilmsg::MatrixConfig::from_values(
            &format!("http://127.0.0.1:{port}"),
            "syt_test_token",
            room,
        )
        .expect("config")
    }

    fn temp_storage(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nilsend-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(dir.join("etc")).unwrap();
        dir
    }

    #[test]
    fn runs_the_nillang_app_and_sends_through_the_host_binding() {
        let (port, handle) = spawn_matrix_server("$event42");
        let config = config_for_local(port, "!allowed:example.org");
        let status = run_app(
            EMBEDDED_SOURCE,
            "!allowed:example.org",
            "নমস্কার Matrix",
            Ok(config),
        )
        .expect("send must succeed");

        assert!(status.contains("$event42"), "{status}");
        let body = handle.join().expect("server");
        let payload: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(payload["msgtype"], "m.text");
        assert_eq!(payload["body"], "নমস্কার Matrix");
    }

    #[test]
    fn unconfigured_host_is_reported_and_never_faked() {
        let err = run_app(
            EMBEDDED_SOURCE,
            "!allowed:example.org",
            "hello",
            Err(nilmsg::MatrixConfig::from_values("http://127.0.0.1:1", "", "!a:b").unwrap_err()),
        )
        .expect_err("must fail");
        assert!(err.contains(nilmsg::ENV_TOKEN), "{err}");
    }

    #[test]
    fn the_app_cannot_redirect_the_token_to_another_room() {
        let config = config_for_local(1, "!allowed:example.org");
        let err = run_app(
            EMBEDDED_SOURCE,
            "!elsewhere:example.org",
            "leak attempt",
            Ok(config),
        )
        .expect_err("must be denied");
        assert!(err.contains("DestinationDenied"), "{err}");
    }

    #[test]
    fn terminal_usage_is_printed_for_an_empty_command() {
        let storage = temp_storage("usage");
        let lines = match run_terminal("nilsend", &storage) {
            Outcome::Immediate(lines) => lines,
            Outcome::Pending { .. } => panic!("help must be immediate"),
        };
        assert!(lines.iter().any(|(line, _)| line.contains("nilsend help")));
        let _ = std::fs::remove_dir_all(&storage);
    }

    /// The manifest file, the constants the package is built with and the
    /// app's `@Native` declarations must not drift apart.
    #[test]
    fn the_manifest_matches_the_package_constants() {
        let manifest = app_manifest().expect("manifest parses");
        assert_eq!(manifest.app_id, APP_ID);
        assert_eq!(manifest.name, APP_TITLE);
        assert_eq!(manifest.version, APP_VERSION);
        assert_eq!(manifest.permissions, vec!["network".to_string()]);
    }

    /// The full package lifecycle: compile → sign → install → verify → run.
    /// The installed payload is what executes, with the manifest's `network`
    /// permission, and the send still lands on the loopback homeserver.
    #[test]
    fn builds_installs_and_runs_the_signed_package() {
        let storage = temp_storage("lifecycle");
        let (package, manifest) = build_package(&storage).expect("build");
        assert!(package.is_file(), "package must exist");
        assert_eq!(manifest.app_id, APP_ID);
        assert_eq!(manifest.permissions, vec!["network".to_string()]);

        let installed = install_package(&storage).expect("install");
        assert_eq!(installed.app_id, APP_ID);
        assert!(apps_dir(&storage).join(APP_ID).is_dir());
        // Signature + payload hash verify after install.
        installed_manifest(&storage).expect("verify installed");

        let (port, handle) = spawn_matrix_server("$event99");
        let config = config_for_local(port, "!allowed:example.org");
        let status = run_installed(&storage, "!allowed:example.org", "from package", Ok(config))
            .expect("installed package must run");
        assert!(status.contains("$event99"), "{status}");
        let body = handle.join().expect("server");
        let payload: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(payload["body"], "from package");

        // Reinstalling an installed package is reported, not duplicated.
        install_package(&storage).expect("idempotent install");
        let _ = std::fs::remove_dir_all(&storage);
    }

    /// Without a session, room listing explains what to do instead of hanging
    /// on the network.
    #[test]
    fn rooms_without_a_session_asks_for_login() {
        let storage = temp_storage("rooms");
        let lines = match run_terminal("nilsend rooms", &storage) {
            Outcome::Immediate(lines) => lines,
            Outcome::Pending { .. } => panic!("no session must answer immediately"),
        };
        assert!(
            lines.iter().any(|(line, _)| line.contains("nilsend login")),
            "{lines:?}"
        );
        let _ = std::fs::remove_dir_all(&storage);
    }

    /// A broken `.nil` source must reach the terminal as a positioned error,
    /// not as a successful "send".
    #[test]
    fn a_syntax_error_is_reported_with_position() {
        let broken = "app Broken {\n    on tick {\n        break\n    }\n}\n";
        let error = run_app(
            broken,
            "!room:example.org",
            "hi",
            Err("unconfigured".into()),
        )
        .expect_err("a syntax error cannot run");
        assert!(error.contains("outside a loop"), "{error}");
        assert!(error.contains("line 3, column 9"), "{error}");
        assert!(error.contains("near 'break'"), "{error}");
    }
}
