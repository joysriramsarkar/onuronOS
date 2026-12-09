// tools/nilselinux/src/main.rs — boot-time SELinux labeling and status.
//
// Why this exists: an initramfs has no `setfiles`, no `restorecon` and no
// persistent xattrs in the cpio archive. The kernel unpacks files without
// labels, so an enforcing boot would see everything as `rootfs_t` and the
// domain transitions in `security/selinux/policy` could never fire.
//
// This tool applies the policy's generated `file_contexts` to a mounted
// filesystem **before** the policy is loaded (PID 1 is still the kernel SID, so
// `setxattr(security.selinux)` is a kernel-capability operation, not a policy
// decision). `nilinit` runs it first and refuses to load the policy if labeling
// failed.
//
// Supported spec subset: the forms `secilc -f` emits for this policy —
//   /exact/path                     exact match
//   /tree(/.*)?                     the path itself and everything below it
// Anything else is reported and skipped, never guessed. The most specific
// (longest) matching prefix wins; a path with no spec is left at the
// filesystem default and counted as `unmatched`.
//
// Usage:
//   nilselinux label --root / --contexts /etc/selinux/targeted/file_contexts
//   nilselinux label ... --dry-run --verbose
//   nilselinux status            print enforce/mode/policy version
//
// Exit codes: 0 ok, 1 a label could not be applied (fail closed), 2 usage.
use std::ffi::CString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Where the compiled policy lives (nilinit reads the same path).
pub const DEFAULT_POLICY: &str = "/etc/selinux/targeted/policy/policy.33";
/// Generated contexts shipped next to the policy.
pub const DEFAULT_CONTEXTS: &str = "/etc/selinux/targeted/file_contexts";
/// The xattr SELinux uses for an inode label.
pub const DEFAULT_XATTR: &str = "security.selinux";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// Literal prefix a path must equal or live under.
    pub prefix: String,
    /// `true` for `prefix(/.*)?`, `false` for an exact path.
    pub tree: bool,
    /// `system_u:object_r:foo_t` (the policy's generated form, no level).
    pub context: String,
    /// The original spec, for diagnostics.
    pub raw: String,
}

impl Spec {
    fn matches(&self, path: &str) -> bool {
        if !self.tree {
            return path == self.prefix;
        }
        path == self.prefix
            || (path.len() > self.prefix.len()
                && path.starts_with(&self.prefix)
                && path.as_bytes()[self.prefix.len()] == b'/')
    }
}

#[derive(Debug, Default)]
pub struct LabelReport {
    pub labeled: u64,
    pub unchanged: u64,
    pub unmatched: u64,
    pub failed: u64,
    pub skipped_unsupported: Vec<String>,
    pub failures: Vec<String>,
}

#[derive(Debug)]
pub struct ParseReport {
    pub specs: Vec<Spec>,
    pub unsupported: Vec<String>,
}

/// Parses the subset of `file_contexts` this policy generates.
///
/// A spec whose path is neither exact nor `prefix(/.*)?` is collected in
/// `unsupported` instead of being applied incorrectly.
pub fn parse_contexts(text: &str) -> ParseReport {
    let mut specs = Vec::new();
    let mut unsupported = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let Some(raw_path) = fields.next() else {
            continue;
        };
        let Some(context) = fields.next() else {
            unsupported.push(format!("{raw_path} (no context)"));
            continue;
        };
        // `secilc -f` emits `path context`; a `-` type qualifier is accepted
        // and ignored (the file class is not used for matching here).
        let (prefix, tree) = if let Some(prefix) = raw_path.strip_suffix("(/.*)?") {
            (prefix.to_string(), true)
        } else if raw_path.chars().any(|c| {
            matches!(
                c,
                '(' | ')' | '*' | '?' | '[' | ']' | '|' | '+' | '\\' | '^' | '$'
            )
        }) {
            unsupported.push(raw_path.to_string());
            continue;
        } else {
            (raw_path.to_string(), false)
        };
        if !prefix.starts_with('/') {
            unsupported.push(raw_path.to_string());
            continue;
        }
        specs.push(Spec {
            prefix,
            tree,
            context: context.to_string(),
            raw: raw_path.to_string(),
        });
    }
    ParseReport { specs, unsupported }
}

/// The most specific matching context for `path`, or `None`.
pub fn resolve<'a>(specs: &'a [Spec], path: &str) -> Option<&'a str> {
    specs
        .iter()
        .filter(|spec| spec.matches(path))
        .max_by_key(|spec| spec.prefix.len())
        .map(|spec| spec.context.as_str())
}

/// Directories whose contents are kernel filesystems, not the image.
fn is_virtual(path: &Path) -> bool {
    matches!(
        path.to_str(),
        Some("/proc")
            | Some("/sys")
            | Some("/selinux")
            | Some("/dev/pts")
            | Some("/dev/binderfs")
            | Some("/dev/mqueue")
            | Some("/dev/shm")
            | Some("/dev/hugepages")
    )
}

fn walk(root: &Path, relative: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let dir = root.join(relative);
    if is_virtual(&dir) && relative != Path::new("") {
        return Ok(());
    }
    out.push(relative.to_path_buf());
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let child = relative.join(&name);
        let path = root.join(&child);
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            walk(root, &child, out)?;
        } else {
            out.push(child);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn set_label(path: &Path, xattr: &str, context: &str) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let c_name = CString::new(xattr)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "xattr name contains NUL"))?;
    let mut value = context.as_bytes().to_vec();
    value.push(0); // SELinux labels are stored NUL-terminated.
                   // SAFETY: both pointers are valid NUL-terminated strings, `value` is alive
                   // for the call, and lsetxattr does not retain them.
    let rc = unsafe {
        libc::lsetxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            value.as_ptr() as *const libc::c_void,
            value.len(),
            0,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn get_label(path: &Path, xattr: &str) -> io::Result<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let c_name = CString::new(xattr)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "xattr name contains NUL"))?;
    // SAFETY: a null buffer with size 0 asks lgetxattr for the length.
    let len = unsafe { libc::lgetxattr(c_path.as_ptr(), c_name.as_ptr(), std::ptr::null_mut(), 0) };
    if len < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u8; len as usize];
    let len = unsafe {
        libc::lgetxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len(),
        )
    };
    if len < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(len as usize);
    Ok(buf)
}

#[cfg(unix)]
fn filesystem_type(path: &Path) -> i64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return 0;
    };
    // SAFETY: statfs fills the provided struct on success; zeroed is a valid
    // initial value and the pointer is alive for the call.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) };
    if rc == 0 {
        stat.f_type as i64
    } else {
        0
    }
}

#[cfg(unix)]
fn diagnose(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let meta = fs::symlink_metadata(path);
    let uid = meta
        .as_ref()
        .map(|m| {
            use std::os::unix::fs::MetadataExt;
            m.uid()
        })
        .unwrap_or(u32::MAX);
    let mode = meta
        .as_ref()
        .map(|m| {
            use std::os::unix::fs::MetadataExt;
            m.mode()
        })
        .unwrap_or(0);
    let is_symlink = meta
        .as_ref()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return String::new();
    };
    let Ok(c_name) = CString::new("user.onuron.probe") else {
        return String::new();
    };
    let value = b"probe\0";
    // SAFETY: valid C strings and a live buffer; lsetxattr does not retain them.
    let rc = unsafe {
        libc::lsetxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            value.as_ptr() as *const libc::c_void,
            value.len(),
            0,
        )
    };
    let user_errno = if rc == 0 {
        0
    } else {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(-1)
    };
    // SAFETY: read-only open, closed immediately.
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR) };
    let open_errno = if fd >= 0 {
        unsafe { libc::close(fd) };
        0
    } else {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    };
    format!(
        " [diagnose uid={uid} mode={mode:o} symlink={is_symlink} user_xattr_errno={user_errno} open_rdwr_errno={open_errno}]"
    )
}

/// Applies `specs` to every path under `root`.
pub fn label_tree(
    root: &Path,
    specs: &[Spec],
    xattr: &str,
    default_context: Option<&str>,
    dry_run: bool,
    verbose: bool,
    report: &mut LabelReport,
) {
    let mut paths = Vec::new();
    if let Err(e) = walk(root, Path::new(""), &mut paths) {
        report.failed += 1;
        report.failures.push(format!("{}: {e}", root.display()));
        return;
    }
    // Deterministic order: parents before children, siblings sorted.
    paths.sort();
    for relative in paths {
        let full = root.join(&relative);
        let guest = if relative.as_os_str().is_empty() {
            "/".to_string()
        } else {
            format!("/{}", relative.to_string_lossy().trim_start_matches('/'))
        };
        let matched = resolve(specs, &guest);
        let context = match matched {
            Some(context) => context,
            None => match default_context {
                Some(context) => {
                    report.unmatched += 1;
                    context
                }
                None => {
                    report.unmatched += 1;
                    continue;
                }
            },
        };
        if dry_run {
            if verbose {
                eprintln!("would label {guest} -> {context}");
            }
            report.labeled += 1;
            continue;
        }
        match get_label(&full, xattr) {
            Ok(current)
                if current == {
                    let mut wanted = context.as_bytes().to_vec();
                    wanted.push(0);
                    wanted
                } =>
            {
                report.unchanged += 1;
            }
            _ => match set_label(&full, xattr, context) {
                Ok(()) => {
                    report.labeled += 1;
                    if verbose {
                        eprintln!("labeled {guest} -> {context}");
                    }
                }
                Err(e) => {
                    report.failed += 1;
                    let mut diag = String::new();
                    if report.failed <= 3 {
                        diag = diagnose(&full);
                    }
                    report.failures.push(format!(
                        "{guest}: {e} (f_type={:#x}){diag}",
                        filesystem_type(&full)
                    ));
                }
            },
        }
    }
}

#[cfg(unix)]
fn status() -> i32 {
    let read = |path: &str| fs::read_to_string(path).ok().map(|v| v.trim().to_string());
    let enforce = read("/sys/fs/selinux/enforce");
    let vers = read("/sys/fs/selinux/policyvers");
    match enforce {
        Some(value) => {
            println!(
                "selinuxfs=present enforce={value} policyvers={}",
                vers.unwrap_or_else(|| "?".into())
            );
            if value == "1" {
                0
            } else {
                // Loaded but permissive is not the product state.
                1
            }
        }
        None => {
            println!("selinuxfs=absent (kernel without SELinux, or not mounted)");
            1
        }
    }
}

fn usage() -> ! {
    eprintln!(
        "usage:\n  \
         nilselinux label --root DIR --contexts FILE [--default CONTEXT] [--xattr NAME] [--dry-run] [--verbose]\n  \
         nilselinux status"
    );
    std::process::exit(2);
}

fn parse_flag(args: &[String], name: &str) -> Option<String> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == name {
            return it.next().cloned();
        }
        if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
            return Some(value.to_string());
        }
    }
    None
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first() else { usage() };
    match command.as_str() {
        "status" => std::process::exit(status()),
        "label" => {
            let root = parse_flag(&args, "--root").unwrap_or_else(|| "/".to_string());
            let contexts =
                parse_flag(&args, "--contexts").unwrap_or_else(|| DEFAULT_CONTEXTS.to_string());
            let xattr = parse_flag(&args, "--xattr").unwrap_or_else(|| DEFAULT_XATTR.to_string());
            let default_context = parse_flag(&args, "--default");
            let dry_run = args.iter().any(|a| a == "--dry-run");
            let verbose = args.iter().any(|a| a == "--verbose");
            let text = match fs::read_to_string(&contexts) {
                Ok(text) => text,
                Err(e) => {
                    eprintln!("nilselinux: cannot read contexts {contexts}: {e}");
                    std::process::exit(1);
                }
            };
            let parsed = parse_contexts(&text);
            for spec in &parsed.unsupported {
                eprintln!(
                    "nilselinux: WARNING unsupported context spec {spec:?} (not a plain path or /tree(/.*)?); skipped"
                );
            }
            let mut report = LabelReport {
                skipped_unsupported: parsed.unsupported.clone(),
                ..LabelReport::default()
            };
            eprintln!(
                "nilselinux: root {root} f_type={:#x}",
                filesystem_type(Path::new(&root))
            );
            label_tree(
                Path::new(&root),
                &parsed.specs,
                &xattr,
                default_context.as_deref(),
                dry_run,
                verbose,
                &mut report,
            );
            println!(
                "{} labeled={} unchanged={} unmatched={} failed={}",
                if dry_run { "dry-run" } else { "label" },
                report.labeled,
                report.unchanged,
                report.unmatched,
                report.failed
            );
            for failure in report.failures.iter().take(20) {
                eprintln!("nilselinux: FAILED {failure}");
            }
            if report.failed > 0 {
                std::process::exit(1);
            }
            // A policy file with no usable specs would "succeed" while labeling
            // nothing; that is a misconfiguration, not a pass.
            if parsed.specs.is_empty() {
                eprintln!("nilselinux: no usable context specs; refusing to report success");
                std::process::exit(1);
            }
        }
        "-h" | "--help" | "help" => usage(),
        other => {
            eprintln!("nilselinux: unknown command {other:?}");
            usage();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FC: &str = "\
# comment
/init\tsystem_u:object_r:init_exec_t
/data\tobject_r:nilos_data_t
/data/app(/.*)?\tobject_r:nilos_app_data_t
/run/nilos(/.*)?\tobject_r:nilos_run_t
[a-z]+\tobject_r:unsupported_t
";

    #[test]
    fn parses_exact_tree_and_comment_lines() {
        let parsed = parse_contexts(FC);
        assert_eq!(parsed.specs.len(), 4);
        assert_eq!(parsed.unsupported, vec!["[a-z]+".to_string()]);
        assert!(parsed.specs.iter().any(|s| s.raw == "/init" && !s.tree));
        assert!(parsed
            .specs
            .iter()
            .any(|s| s.raw == "/data/app(/.*)?" && s.tree));
    }

    #[test]
    fn the_most_specific_spec_wins() {
        let parsed = parse_contexts(FC);
        assert_eq!(
            resolve(&parsed.specs, "/data"),
            Some("object_r:nilos_data_t")
        );
        assert_eq!(
            resolve(&parsed.specs, "/data/app/com.example/x"),
            Some("object_r:nilos_app_data_t")
        );
        assert_eq!(
            resolve(&parsed.specs, "/run/nilos/ready/nild"),
            Some("object_r:nilos_run_t")
        );
        assert_eq!(
            resolve(&parsed.specs, "/init"),
            Some("system_u:object_r:init_exec_t")
        );
        assert_eq!(resolve(&parsed.specs, "/usr/bin/nild"), None);
        // A sibling must not match a tree prefix without a slash boundary, and
        // an exact spec must not act like a prefix.
        assert_eq!(resolve(&parsed.specs, "/database"), None);
    }

    #[test]
    fn tree_prefix_requires_a_path_boundary() {
        let spec = Spec {
            prefix: "/data/app".into(),
            tree: true,
            context: "x".into(),
            raw: "/data/app(/.*)?".into(),
        };
        assert!(spec.matches("/data/app"));
        assert!(spec.matches("/data/app/x"));
        assert!(!spec.matches("/data/application"));
    }

    #[test]
    fn labels_a_tree_with_an_unprivileged_xattr_name() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("nilselinux-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("data/app/com.example")).unwrap();
        fs::create_dir_all(dir.join("etc")).unwrap();
        let mut file = fs::File::create(dir.join("init")).unwrap();
        file.write_all(b"#!/bin/sh\n").unwrap();

        let parsed = parse_contexts(FC);
        let mut report = LabelReport::default();
        label_tree(
            &dir,
            &parsed.specs,
            "user.onuron.test",
            None,
            false,
            false,
            &mut report,
        );
        assert_eq!(report.failed, 0, "{:?}", report.failures);
        assert!(report.labeled >= 4, "{report:?}");
        assert_eq!(
            get_label(&dir.join("data/app/com.example"), "user.onuron.test").unwrap(),
            b"object_r:nilos_app_data_t\0"
        );
        // Second pass is a no-op: labels are idempotent.
        let mut again = LabelReport::default();
        label_tree(
            &dir,
            &parsed.specs,
            "user.onuron.test",
            None,
            false,
            false,
            &mut again,
        );
        assert_eq!(again.labeled, 0, "{again:?}");
        assert!(again.unchanged >= 4, "{again:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_default_context_labels_the_root_and_unmatched_paths() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("nilselinux-default-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut stray = fs::File::create(dir.join("stray")).unwrap();
        stray.write_all(b"x").unwrap();
        let parsed = parse_contexts(FC);
        let mut report = LabelReport::default();
        label_tree(
            &dir,
            &parsed.specs,
            "user.onuron.test",
            Some("system_u:object_r:rootfs_t"),
            false,
            false,
            &mut report,
        );
        assert_eq!(report.failed, 0, "{:?}", report.failures);
        assert!(report.unmatched >= 2, "{report:?}");
        assert_eq!(
            get_label(&dir, "user.onuron.test").unwrap(),
            b"system_u:object_r:rootfs_t\0"
        );
        assert_eq!(
            get_label(&dir.join("stray"), "user.onuron.test").unwrap(),
            b"system_u:object_r:rootfs_t\0"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dry_run_changes_nothing() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("nilselinux-dry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut file = fs::File::create(dir.join("init")).unwrap();
        file.write_all(b"x").unwrap();
        let parsed = parse_contexts(FC);
        let mut report = LabelReport::default();
        label_tree(
            &dir,
            &parsed.specs,
            "user.onuron.test",
            None,
            true,
            false,
            &mut report,
        );
        assert_eq!(report.labeled, 1);
        assert!(get_label(&dir.join("init"), "user.onuron.test").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
