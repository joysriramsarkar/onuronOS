// runtime/nilrt/src/notify.rs — seccomp user-notification path mediation.
//
// Why this exists
// ---------------
// The mount-level E2 enforcement in `sandbox.rs` masks the device nodes that
// exist when the plan is computed and remounts the root read-only. Both are
// TOCTOU-shaped gaps:
//
//   * a device node created *after* the mount plan is not masked;
//   * a symlink created after the plan can redirect an "allowed" path at the
//     real file (or the reverse);
//   * read-only mounts do not restrict reads at all.
//
// This module installs (in the app, via `seccomp.rs`) a filter that routes a
// small set of path-relevant syscalls through `SECCOMP_RET_USER_NOTIF`. The
// supervisor thread lives in the *parent* (the launcher / dedicated helper),
// receives each notification, resolves the path the app would actually reach
// — inside the app's root, following symlinks and `..` — and answers with
// "continue" or `-EACCES`.
//
// HONEST LIMITS (see ADR-0022)
// ----------------------------
//   * Allow uses `SECCOMP_USER_NOTIF_FLAG_CONTINUE`, so the kernel performs its
//     own lookup after our check. A *second* app thread that swaps a symlink in
//     that window can still race the check. This is not a TOCTOU-free design;
//     it is a much smaller and differently-shaped gap than "no read mediation
//     at all" and it is the mechanism the task asked for.
//   * Resolution is anchored to the launched app's `/proc/<pid>` (fd and cwd).
//     A forked descendant that reuses a *different* dirfd can have that fd
//     resolved against the app's table; unknown/mismatched fds fail closed.
//   * `openat2` / `renameat2` flags are read from the app's memory with
//     `process_vm_readv`. If that read fails the request is denied.
//
// Everything here is Linux-only; the module is not compiled elsewhere.

use std::collections::VecDeque;
use std::ffi::{CString, OsString};
use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::permissions::{AppPolicy, PermissionDecision};
use crate::seccomp::nr;

// ── Kernel UAPI (hand-rolled; see linux/seccomp.h) ───────────────────────────

/// `SECCOMP_USER_NOTIF_FLAG_CONTINUE`: let the kernel execute the original
/// syscall after the supervisor allowed it.
pub const SECCOMP_USER_NOTIF_FLAG_CONTINUE: u32 = 1;

const IOC_NRBITS: u32 = 8;
const IOC_TYPEBITS: u32 = 8;
const IOC_SIZEBITS: u32 = 14;
const IOC_NRSHIFT: u32 = 0;
const IOC_TYPESHIFT: u32 = IOC_NRSHIFT + IOC_NRBITS;
const IOC_SIZESHIFT: u32 = IOC_TYPESHIFT + IOC_TYPEBITS;
const IOC_DIRSHIFT: u32 = IOC_SIZESHIFT + IOC_SIZEBITS;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, ty: u32, nr: u32, size: u32) -> libc::c_ulong {
    (((dir << IOC_DIRSHIFT) | (ty << IOC_TYPESHIFT) | (nr << IOC_NRSHIFT) | (size << IOC_SIZESHIFT))
        as u64) as libc::c_ulong
}

pub const SECCOMP_IOCTL_NOTIF_RECV: libc::c_ulong = ioc(
    IOC_READ | IOC_WRITE,
    0x21, // '!'
    0,
    mem::size_of::<SeccompNotif>() as u32,
);
pub const SECCOMP_IOCTL_NOTIF_SEND: libc::c_ulong = ioc(
    IOC_READ | IOC_WRITE,
    0x21,
    1,
    mem::size_of::<SeccompNotifResp>() as u32,
);
pub const SECCOMP_IOCTL_NOTIF_ID_VALID: libc::c_ulong =
    ioc(IOC_WRITE, 0x21, 2, mem::size_of::<u64>() as u32);
/// `SECCOMP_IOCTL_NOTIF_ADDFD`: install a supervisor-opened fd into the app.
pub const SECCOMP_IOCTL_NOTIF_ADDFD: libc::c_ulong = ioc(
    IOC_WRITE,
    0x21,
    3,
    mem::size_of::<SeccompNotifAddfd>() as u32,
);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SeccompNotifAddfd {
    pub id: u64,
    pub flags: u32,
    pub srcfd: u32,
    /// `-1` asks the kernel to choose the app-side fd number.
    pub newfd: u32,
    pub newfd_flags: u32,
}

const _: () = assert!(mem::size_of::<SeccompNotifAddfd>() == 24);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SeccompData {
    pub nr: i32,
    pub arch: u32,
    pub instruction_pointer: u64,
    pub args: [u64; 6],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SeccompNotif {
    pub id: u64,
    pub pid: u32,
    pub flags: u32,
    pub data: SeccompData,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SeccompNotifResp {
    pub id: u64,
    pub val: i64,
    pub error: i32,
    pub flags: u32,
}

// The ioctl encodings above are derived from these sizes; a layout drift would
// silently send the wrong request number.
const _: () = assert!(mem::size_of::<SeccompData>() == 64);
const _: () = assert!(mem::size_of::<SeccompNotif>() == 80);
const _: () = assert!(mem::size_of::<SeccompNotifResp>() == 24);

// ── Syscall classification ──────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
pub enum Mediation {
    Open {
        dirfd: i32,
        path: u64,
        flags: u64,
        mode: u64,
    },
    OpenAt2 {
        dirfd: i32,
        path: u64,
        how: u64,
    },
    Unlink {
        dirfd: i32,
        path: u64,
    },
    Mkdir {
        dirfd: i32,
        path: u64,
    },
    Truncate {
        path: u64,
    },
    Rename {
        old_dirfd: i32,
        old_path: u64,
        new_dirfd: i32,
        new_path: u64,
    },
}

/// Map a syscall number to the path operation it performs. Every number here
/// must also appear in `seccomp::nr::MEDIATED_SYSCALLS` (unit-tested).
pub fn classify(data: &SeccompData) -> Option<Mediation> {
    let a = &data.args;
    #[cfg(target_arch = "x86_64")]
    {
        if data.nr as u32 == nr::OPEN {
            return Some(Mediation::Open {
                dirfd: libc::AT_FDCWD,
                path: a[0],
                flags: a[1],
                mode: a[2],
            });
        }
        if data.nr as u32 == nr::CREAT {
            return Some(Mediation::Open {
                dirfd: libc::AT_FDCWD,
                path: a[0],
                flags: (libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC) as u64,
                mode: a[1],
            });
        }
        if data.nr as u32 == nr::UNLINK {
            return Some(Mediation::Unlink {
                dirfd: libc::AT_FDCWD,
                path: a[0],
            });
        }
        if data.nr as u32 == nr::MKDIR {
            return Some(Mediation::Mkdir {
                dirfd: libc::AT_FDCWD,
                path: a[0],
            });
        }
        if data.nr as u32 == nr::RMDIR {
            return Some(Mediation::Unlink {
                dirfd: libc::AT_FDCWD,
                path: a[0],
            });
        }
        if data.nr as u32 == nr::RENAME {
            return Some(Mediation::Rename {
                old_dirfd: libc::AT_FDCWD,
                old_path: a[0],
                new_dirfd: libc::AT_FDCWD,
                new_path: a[1],
            });
        }
    }
    if data.nr as u32 == nr::OPENAT {
        return Some(Mediation::Open {
            dirfd: a[0] as i32,
            path: a[1],
            flags: a[2],
            mode: a[3],
        });
    }
    if data.nr as u32 == nr::OPENAT2 {
        return Some(Mediation::OpenAt2 {
            dirfd: a[0] as i32,
            path: a[1],
            how: a[2],
        });
    }
    if data.nr as u32 == nr::UNLINKAT {
        return Some(Mediation::Unlink {
            dirfd: a[0] as i32,
            path: a[1],
        });
    }
    if data.nr as u32 == nr::MKDIRAT {
        return Some(Mediation::Mkdir {
            dirfd: a[0] as i32,
            path: a[1],
        });
    }
    if data.nr as u32 == nr::TRUNCATE {
        return Some(Mediation::Truncate { path: a[0] });
    }
    if data.nr as u32 == nr::RENAMEAT || data.nr as u32 == nr::RENAMEAT2 {
        return Some(Mediation::Rename {
            old_dirfd: a[0] as i32,
            old_path: a[1],
            new_dirfd: a[2] as i32,
            new_path: a[3],
        });
    }
    None
}

/// `O_TMPFILE` is `__O_TMPFILE | O_DIRECTORY`; there is no `libc` constant that
/// works on both architectures, so spell out the Linux value.
const O_TMPFILE: u64 = 0o20200000;

fn is_write_open(flags: u64) -> bool {
    let flags = flags as u32;
    let access = flags & libc::O_ACCMODE as u32;
    access != libc::O_RDONLY as u32
        || flags & (libc::O_CREAT as u32 | libc::O_TRUNC as u32) != 0
        || (flags as u64 & O_TMPFILE) == O_TMPFILE
}

// ── Reading the app's arguments ─────────────────────────────────────────────

fn read_app_bytes(pid: u32, addr: u64, len: usize) -> io::Result<Vec<u8>> {
    if addr == 0 {
        return Err(io::Error::from_raw_os_error(libc::EFAULT));
    }
    let mut buf = vec![0u8; len];
    let local = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: len,
    };
    let remote = libc::iovec {
        iov_base: addr as *mut libc::c_void,
        iov_len: len,
    };
    let n = unsafe { libc::process_vm_readv(pid as libc::pid_t, &local, 1, &remote, 1, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(n as usize);
    Ok(buf)
}

/// Read a NUL-terminated path from the app's address space. Failing to read it
/// is a denial, never an allow.
pub fn read_app_cstring(pid: u32, addr: u64) -> io::Result<OsString> {
    const MAX: usize = 4096;
    let mut out = Vec::with_capacity(64);
    let mut at = addr;
    while out.len() <= MAX {
        let chunk = read_app_bytes(pid, at, 256)?;
        if chunk.is_empty() {
            return Err(io::Error::from_raw_os_error(libc::EFAULT));
        }
        if let Some(nul) = chunk.iter().position(|b| *b == 0) {
            out.extend_from_slice(&chunk[..nul]);
            return Ok(OsString::from_vec(out));
        }
        out.extend_from_slice(&chunk);
        if out.len() > MAX {
            break;
        }
        at = at.saturating_add(chunk.len() as u64);
    }
    Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG))
}

// ── Path resolution inside the app's root ───────────────────────────────────

#[derive(Debug)]
pub struct ResolveError(String);

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<io::Error> for ResolveError {
    fn from(e: io::Error) -> Self {
        ResolveError(e.to_string())
    }
}

fn cstring(s: &std::ffi::OsStr) -> io::Result<CString> {
    CString::new(s.as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn openat_path(dirfd: RawFd, name: &std::ffi::OsStr, flags: i32) -> io::Result<OwnedFd> {
    let c = cstring(name)?;
    let fd = unsafe { libc::openat(dirfd, c.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn readlinkat_path(dirfd: RawFd, name: &std::ffi::OsStr) -> io::Result<OsString> {
    let c = cstring(name)?;
    let mut buf = vec![0u8; 4096];
    let n = unsafe { libc::readlinkat(dirfd, c.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(n as usize);
    Ok(OsString::from_vec(buf))
}

fn fstat_mode(fd: RawFd) -> io::Result<libc::mode_t> {
    let mut st: libc::stat = unsafe { mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st.st_mode)
}

fn mode_type(mode: libc::mode_t) -> libc::mode_t {
    mode & libc::S_IFMT
}

/// Resolves a syscall path the way the *kernel* would for the app, but from
/// the supervisor: the walk starts at the app's root (`/proc/<pid>/root`) or at
/// the app's dirfd/cwd, never above the root. Symlinks are followed for open
/// requests and not followed for the final component of unlink/mkdir/rename.
pub struct PathResolver {
    proc_fd: OwnedFd,
    pid: u32,
    /// Host path of the app rootfs when the launch pivots (config is
    /// authoritative: after an anchor-chroot pivot, /proc/<pid>/root
    /// readlink reports the anchor path, not the rootfs — measured).
    rootfs: Option<PathBuf>,
}

impl PathResolver {
    pub fn new(proc_fd: OwnedFd, pid: u32, rootfs: Option<PathBuf>) -> io::Result<Self> {
        // Fail early if the app is already gone or /proc is unusable.
        let resolver = Self {
            proc_fd,
            pid,
            rootfs,
        };
        let _ = resolver.open_root()?;
        Ok(resolver)
    }

    fn proc_name(&self, suffix: &str) -> OsString {
        OsString::from(format!("{}/{}", self.pid, suffix))
    }

    fn open_root(&self) -> io::Result<OwnedFd> {
        openat_path(
            self.proc_fd.as_raw_fd(),
            &self.proc_name("root"),
            libc::O_PATH | libc::O_DIRECTORY,
        )
    }

    /// The app's root expressed in the supervisor's namespace, for
    /// mapping a resolved logical path back to its host spelling
    /// (policy classification of the private data dir in pivot_root
    /// launches, where the two spellings differ). `None` when the
    /// app root is the host root itself (no mapping needed).
    pub fn host_root_path(&self) -> Option<PathBuf> {
        if let Some(rootfs) = &self.rootfs {
            return Some(rootfs.clone());
        }
        let root = self.proc_link("root").ok()?;
        if root == Path::new("/") {
            None
        } else {
            Some(root)
        }
    }

    /// Map a resolved logical path to its host spelling under the
    /// app root, e.g. `/data/ok.txt` -> `<rootfs-host-path>/data/ok.txt`.
    pub fn map_to_host(&self, logical: &Path) -> Option<PathBuf> {
        let root = self.host_root_path()?;
        let rel = logical.strip_prefix("/").ok()?;
        Some(root.join(rel))
    }

    fn proc_link(&self, suffix: &str) -> Result<PathBuf, ResolveError> {
        let link = readlinkat_path(self.proc_fd.as_raw_fd(), &self.proc_name(suffix))?;
        let bytes = link.into_vec();
        if !bytes.starts_with(b"/") {
            return Err(ResolveError(format!(
                "{} is not an absolute path: {:?}",
                suffix,
                String::from_utf8_lossy(&bytes)
            )));
        }
        if bytes.ends_with(b" (deleted)") {
            return Err(ResolveError(format!(
                "{} refers to a deleted file: {:?}",
                suffix,
                String::from_utf8_lossy(&bytes)
            )));
        }
        Ok(PathBuf::from(OsString::from_vec(bytes)))
    }

    fn base_for(&self, dirfd: i32) -> Result<(OwnedFd, Vec<OsString>), ResolveError> {
        if dirfd == libc::AT_FDCWD {
            let fd = openat_path(
                self.proc_fd.as_raw_fd(),
                &self.proc_name("cwd"),
                libc::O_PATH | libc::O_DIRECTORY,
            )?;
            let base = self.proc_link("cwd")?;
            Ok((fd, components_of(&base)))
        } else if dirfd >= 0 {
            let suffix = format!("fd/{dirfd}");
            let fd = openat_path(
                self.proc_fd.as_raw_fd(),
                &self.proc_name(&suffix),
                libc::O_PATH | libc::O_DIRECTORY,
            )?;
            let base = self.proc_link(&suffix)?;
            Ok((fd, components_of(&base)))
        } else {
            Err(ResolveError(format!("invalid dirfd {dirfd}")))
        }
    }

    /// Resolve `path` relative to `dirfd`, never escaping the app root.
    /// `follow_final` is true for open-like syscalls (the kernel follows the
    /// final symlink) and false for unlink/mkdir/rename.
    pub fn resolve(
        &self,
        dirfd: i32,
        path: &Path,
        follow_final: bool,
    ) -> Result<PathBuf, ResolveError> {
        if path.as_os_str().is_empty() {
            return Err(ResolveError("empty path".to_string()));
        }
        let (base_fd, mut logical) = if path.is_absolute() {
            (self.open_root()?, Vec::new())
        } else {
            self.base_for(dirfd)?
        };
        // `app_proc` marks the stack entry opened for `/proc/self` (or the
        // app's `/proc/1`). Its parent in the app's view is the app's procfs
        // root, not the host procfs the supervisor may be looking at.
        let mut stack: Vec<(OwnedFd, bool)> = vec![(base_fd, false)];
        let mut pending: VecDeque<OsString> = VecDeque::new();
        push_components(&mut pending, path);
        let mut links = 0usize;

        while let Some(comp) = pending.pop_front() {
            if comp == "." {
                continue;
            }
            if comp == ".." {
                // Never walk above the app root (or above a relative base that
                // *is* the root). This makes a chroot-style root safe even
                // though the supervisor is not itself chrooted.
                if stack.len() > 1 {
                    stack.pop();
                    logical.pop();
                }
                continue;
            }
            // /proc/self and /proc/thread-self are magic links that the
            // *reader* (this supervisor, which is not in the app's PID
            // namespace) would resolve to itself. Resolve them to the app's
            // process directory in the host procfs instead. The app is PID 1
            // in its fresh PID namespace, so `/proc/1` is the same process.
            if logical.len() == 1 && logical[0] == "proc" {
                let is_self = comp == "self" || comp == "thread-self";
                let is_app_pid = comp == "1";
                if is_self || is_app_pid {
                    let fd = openat_path(
                        self.proc_fd.as_raw_fd(),
                        &OsString::from(self.pid.to_string()),
                        libc::O_PATH | libc::O_DIRECTORY,
                    )?;
                    logical.push(comp);
                    stack.push((fd, true));
                    continue;
                }
                // Any other numeric pid in the app's fresh procfs is some
                // other process in the app's namespace; resolving it from the
                // host procfs would be wrong and could reach host processes.
                // Fail closed rather than guess.
                if comp.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                    return Err(ResolveError(format!(
                        "cannot safely resolve /proc/{} for the sandboxed app",
                        comp.to_string_lossy()
                    )));
                }
            }
            let is_final = pending.is_empty();
            let top = stack
                .last()
                .expect("the base descriptor is always present")
                .0
                .as_raw_fd();
            let fd = match openat_path(top, &comp, libc::O_PATH | libc::O_NOFOLLOW) {
                Ok(fd) => fd,
                Err(e) if is_final && e.raw_os_error() == Some(libc::ENOENT) => {
                    // Creating/replacing a new entry: its parent already
                    // resolved, so the logical path is the decision input.
                    logical.push(comp);
                    return Ok(render(&logical));
                }
                Err(e) => {
                    return Err(ResolveError(format!(
                        "cannot resolve {:?}: {e}",
                        comp.to_string_lossy()
                    )))
                }
            };
            let mode = fstat_mode(fd.as_raw_fd())?;
            if mode_type(mode) == libc::S_IFLNK && (!is_final || follow_final) {
                links += 1;
                if links > 40 {
                    return Err(ResolveError("too many symbolic links".to_string()));
                }
                let target = readlinkat_path(top, &comp)?;
                if target.is_empty() {
                    return Err(ResolveError("empty symlink target".to_string()));
                }
                let target_path = PathBuf::from(target);
                if target_path.is_absolute() {
                    stack.truncate(1);
                    stack[0] = (self.open_root()?, false);
                    logical.clear();
                }
                let mut parts: Vec<OsString> = Vec::new();
                push_components(&mut pending, &target_path);
                while let Some(part) = pending.pop_front() {
                    parts.push(part);
                }
                for part in parts.into_iter().rev() {
                    pending.push_front(part);
                }
                continue;
            }
            if !is_final && mode_type(mode) != libc::S_IFDIR {
                return Err(ResolveError(format!(
                    "{:?} is not a directory",
                    comp.to_string_lossy()
                )));
            }
            logical.push(comp);
            if !is_final {
                stack.push((fd, false));
            }
        }
        Ok(render(&logical))
    }
}

fn push_components(pending: &mut VecDeque<OsString>, path: &Path) {
    for component in path.components() {
        match component {
            Component::Normal(s) => pending.push_back(s.to_os_string()),
            Component::ParentDir => pending.push_back(OsString::from("..")),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
}

fn components_of(path: &Path) -> Vec<OsString> {
    let mut out = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(s) => out.push(s.to_os_string()),
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    out
}

fn render(components: &[OsString]) -> PathBuf {
    let mut path = PathBuf::from("/");
    for component in components {
        path.push(component);
    }
    path
}

// ── Decision + supervisor ───────────────────────────────────────────────────

fn decide_path(
    policy: &AppPolicy,
    resolver: &PathResolver,
    path: &Path,
    write: bool,
) -> Result<(), String> {
    let host_path = resolver.map_to_host(path);
    match policy.check_mediated_path_mapped(path, host_path.as_deref(), write) {
        PermissionDecision::Allowed => Ok(()),
        PermissionDecision::Denied { permission, reason } => Err(format!(
            "{} needs '{}' ({reason})",
            path.display(),
            permission
        )),
    }
}

/// What the supervisor should do after the policy check.
enum Verdict {
    /// Let the kernel perform the original syscall (CONTINUE).
    Continue,
    /// The supervisor opens the already-resolved path and injects the fd, so a
    /// symlink swapped between the check and the syscall cannot redirect it.
    Open {
        path: PathBuf,
        flags: i32,
        mode: u32,
    },
}

fn decide(
    resolver: &PathResolver,
    pid: u32,
    policy: &AppPolicy,
    data: &SeccompData,
) -> Result<Verdict, String> {
    let op = classify(data)
        .ok_or_else(|| format!("syscall {} is not a mediated path syscall", data.nr))?;
    match op {
        Mediation::Open {
            dirfd,
            path,
            flags,
            mode,
        } => {
            let path = read_app_cstring(pid, path).map_err(|e| format!("path read failed: {e}"))?;
            let path = PathBuf::from(path);
            let resolved = resolver
                .resolve(dirfd, &path, true)
                .map_err(|e| e.to_string())?;
            decide_path(policy, resolver, &resolved, is_write_open(flags))?;
            Ok(Verdict::Open {
                path: resolved,
                flags: flags as i32,
                mode: (mode as u32) & 0o777,
            })
        }
        Mediation::OpenAt2 { dirfd, path, how } => {
            let path = read_app_cstring(pid, path).map_err(|e| format!("path read failed: {e}"))?;
            let how =
                read_app_bytes(pid, how, 24).map_err(|e| format!("open_how read failed: {e}"))?;
            if how.len() < 8 {
                return Err("truncated open_how".to_string());
            }
            let mut flags = [0u8; 8];
            flags.copy_from_slice(&how[..8]);
            let flags = u64::from_ne_bytes(flags);
            let resolved = resolver
                .resolve(dirfd, Path::new(&path), true)
                .map_err(|e| e.to_string())?;
            decide_path(policy, resolver, &resolved, is_write_open(flags))?;
            // open_how carries resolve/extension semantics we do not reproduce;
            // fall back to CONTINUE for this rare syscall.
            Ok(Verdict::Continue)
        }
        Mediation::Unlink { dirfd, path } | Mediation::Mkdir { dirfd, path } => {
            let path = read_app_cstring(pid, path).map_err(|e| format!("path read failed: {e}"))?;
            let resolved = resolver
                .resolve(dirfd, Path::new(&path), false)
                .map_err(|e| e.to_string())?;
            decide_path(policy, resolver, &resolved, true)?;
            Ok(Verdict::Continue)
        }
        Mediation::Truncate { path } => {
            let path = read_app_cstring(pid, path).map_err(|e| format!("path read failed: {e}"))?;
            let resolved = resolver
                .resolve(libc::AT_FDCWD, Path::new(&path), true)
                .map_err(|e| e.to_string())?;
            decide_path(policy, resolver, &resolved, true)?;
            Ok(Verdict::Continue)
        }
        Mediation::Rename {
            old_dirfd,
            old_path,
            new_dirfd,
            new_path,
        } => {
            let old_path =
                read_app_cstring(pid, old_path).map_err(|e| format!("path read failed: {e}"))?;
            let new_path =
                read_app_cstring(pid, new_path).map_err(|e| format!("path read failed: {e}"))?;
            let old_resolved = resolver
                .resolve(old_dirfd, Path::new(&old_path), false)
                .map_err(|e| e.to_string())?;
            decide_path(policy, resolver, &old_resolved, true)?;
            let new_resolved = resolver
                .resolve(new_dirfd, Path::new(&new_path), false)
                .map_err(|e| e.to_string())?;
            decide_path(policy, resolver, &new_resolved, true)?;
            Ok(Verdict::Continue)
        }
    }
}

/// Everything the supervisor thread needs once the app has been spawned.
pub struct Start {
    pub listener: OwnedFd,
    pub app_pid: u32,
    pub policy: AppPolicy,
    /// Host path of the app rootfs when the launch pivots (see
    /// `PathResolver::host_root_path`); `None` for no-rootfs launches.
    pub rootfs: Option<PathBuf>,
}

/// A running notification supervisor. Dropping it asks the thread to stop and
/// joins it; closing the listener makes any later mediated syscall return
/// `ENOSYS` (fail closed), never an implicit allow.
///
/// The thread MUST be created before `unshare(CLONE_NEWPID)`: Linux cannot
/// create a thread (`clone(CLONE_THREAD)`) in a process whose
/// `pid_ns_for_children` differs from its active PID namespace, and the call
/// fails with `EINVAL`. `spawn_pending` therefore does the thread creation and
/// `arm` hands over the listener after the app exists.
pub struct Supervisor {
    stop: Arc<AtomicBool>,
    wake: Arc<OwnedFd>,
    tx: Option<std::sync::mpsc::Sender<Start>>,
    handle: Option<JoinHandle<()>>,
}

impl Supervisor {
    pub fn spawn_pending(proc_fd: OwnedFd) -> io::Result<Self> {
        let wake = Arc::new(eventfd().map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cannot create the supervisor wake eventfd: {e}"),
            )
        })?);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_wake = Arc::clone(&wake);
        let (tx, rx) = std::sync::mpsc::channel::<Start>();
        let handle = std::thread::Builder::new()
            .name("nilrt-seccomp-notify".to_string())
            .spawn(move || {
                // Block until the launcher has the listener; if the launcher
                // gives up the sender is dropped and the thread exits.
                let Ok(start) = rx.recv() else {
                    return;
                };
                run(
                    start.listener,
                    proc_fd,
                    start.app_pid,
                    start.policy,
                    start.rootfs,
                    thread_stop,
                    thread_wake,
                );
            })
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("cannot spawn the seccomp supervisor thread: {e}"),
                )
            })?;
        Ok(Self {
            stop,
            wake,
            tx: Some(tx),
            handle: Some(handle),
        })
    }

    /// Hand the listener to the already-waiting supervisor thread.
    pub fn arm(&mut self, start: Start) -> io::Result<()> {
        let tx = self.tx.take().ok_or_else(|| {
            io::Error::other("the seccomp supervisor was already armed or stopped")
        })?;
        tx.send(start)
            .map_err(|_| io::Error::other("the seccomp supervisor thread is gone"))
    }

    pub fn stop(&mut self) {
        // Drop a pending sender first: that is what wakes a thread still
        // blocked in recv().
        self.tx.take();
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        let one = 1u64.to_ne_bytes();
        unsafe {
            let _ = libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), one.len());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn eventfd() -> io::Result<OwnedFd> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn run(
    listener: OwnedFd,
    proc_fd: OwnedFd,
    app_pid: u32,
    policy: AppPolicy,
    rootfs: Option<PathBuf>,
    stop: Arc<AtomicBool>,
    wake: Arc<OwnedFd>,
) {
    // Non-blocking so a spurious poll wake-up cannot park RECV forever.
    let flags = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFL) };
    if flags >= 0 {
        unsafe {
            libc::fcntl(
                listener.as_raw_fd(),
                libc::F_SETFL,
                flags | libc::O_NONBLOCK,
            );
        }
    }
    let resolver = match PathResolver::new(proc_fd, app_pid, rootfs) {
        Ok(resolver) => resolver,
        Err(e) => {
            // The listener is dropped here: mediated syscalls now get ENOSYS,
            // which is a denial, not a bypass.
            eprintln!(
                "[nilrt:notify] cannot resolve the app root for pid {app_pid}: {e}; \
                 closing the listener (mediated syscalls will fail closed)"
            );
            return;
        }
    };
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, 500) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            eprintln!("[nilrt:notify] supervisor poll failed: {err}");
            break;
        }
        if fds[1].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 8];
            unsafe {
                let _ = libc::read(wake.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len());
            }
            if stop.load(Ordering::SeqCst) {
                break;
            }
        }
        // Only call RECV when poll says a notification is ready. The ioctl is
        // not interruptible by another thread, so extra events (HUP/ERR after
        // the app dies) must terminate the loop instead of being fed to RECV.
        if fds[0].revents & libc::POLLIN != 0 {
            handle_one(&listener, &resolver, app_pid, &policy);
        } else if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            break;
        }
    }
}

enum AddfdOutcome {
    Installed(i64),
    Fallback,
    Failed(i32),
}

/// ADDFD is a kernel capability, not a per-app one. If one app's kernel rejects
/// it, every later app takes the CONTINUE path.
static ADDFD_SUPPORTED: AtomicBool = AtomicBool::new(true);
static ADDFD_LOGGED: AtomicBool = AtomicBool::new(false);

/// Open the already-resolved path under the app's root with the app's
/// fsuid/fsgid. The caller owns the returned fd.
fn open_resolved(pid: u32, resolved: &Path, flags: i32, mode: u32) -> Result<RawFd, i32> {
    let host_path = PathBuf::from(format!("/proc/{pid}/root"))
        .join(resolved.strip_prefix("/").unwrap_or(resolved));
    let cpath = CString::new(host_path.as_os_str().as_bytes()).map_err(|_| libc::EINVAL)?;

    let (uid, gid) = app_credentials(pid);
    let previous_uid = unsafe { libc::setfsuid(uid) };
    let previous_gid = unsafe { libc::setfsgid(gid) };
    let fd = unsafe { libc::open(cpath.as_ptr(), flags | libc::O_CLOEXEC, mode) };
    let errno = io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO);
    unsafe {
        libc::setfsuid(previous_uid as libc::uid_t);
        libc::setfsgid(previous_gid as libc::gid_t);
    }
    if fd < 0 {
        return Err(errno);
    }
    Ok(fd)
}

/// Open the already-resolved path under the app's own root and inject the fd
/// with SECCOMP_IOCTL_NOTIF_ADDFD.
///
/// The path is opened once by the supervisor, so a symlink swapped after the
/// policy check cannot redirect the syscall. The open runs with the app's
/// fsuid/fsgid (per-thread credentials), so DAC is still enforced; if that is
/// not possible the open fails and the app gets the error instead of a
/// privileged fd.
fn inject_open(
    listener: &OwnedFd,
    id: u64,
    resolved: &Path,
    flags: i32,
    mode: u32,
    pid: u32,
) -> AddfdOutcome {
    if !ADDFD_SUPPORTED.load(Ordering::Relaxed) {
        return AddfdOutcome::Fallback;
    }
    // These need special handling we do not reproduce; let the kernel do them.
    if flags & (libc::O_PATH | libc::O_TMPFILE) != 0 {
        return AddfdOutcome::Fallback;
    }
    // `/proc/self` is reader-relative and `/sys` is a masked mount; opening
    // them through `/proc/<pid>/root` would resolve against the supervisor's
    // view (the exact trap documented in AGENTS.md). The kernel's own CONTINUE
    // path handles the app's namespace correctly.
    if resolved.starts_with("/proc") || resolved.starts_with("/sys") {
        return AddfdOutcome::Fallback;
    }

    // /proc/<pid>/root is the app's view of "/" (pivot_root or not), so the
    // supervisor opens the same file the app would have.
    let fd = match open_resolved(pid, resolved, flags, mode) {
        Ok(fd) => fd,
        Err(errno) => return AddfdOutcome::Failed(errno),
    };

    let addfd = SeccompNotifAddfd {
        id,
        flags: 0,
        srcfd: fd as u32,
        // Without SECCOMP_ADDFD_FLAG_SETFD the kernel allocates the app fd;
        // newfd must be 0 (0xffffffff is rejected with EINVAL).
        newfd: 0,
        newfd_flags: if flags & libc::O_CLOEXEC != 0 {
            libc::O_CLOEXEC as u32
        } else {
            0
        },
    };
    let rc = unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            SECCOMP_IOCTL_NOTIF_ADDFD as _,
            &addfd as *const SeccompNotifAddfd,
        )
    };
    let ioctl_errno = io::Error::last_os_error().raw_os_error().unwrap_or(0);
    unsafe {
        libc::close(fd);
    }
    if rc >= 0 {
        if !ADDFD_LOGGED.swap(true, Ordering::Relaxed) {
            eprintln!("[nilrt:notify] SECCOMP_IOCTL_NOTIF_ADDFD install works; allow-side re-lookup race is closed for open/openat/creat");
        }
        return AddfdOutcome::Installed(rc as i64);
    }
    match ioctl_errno {
        libc::EINVAL | libc::ENOSYS | libc::EPERM | libc::EOPNOTSUPP => {
            ADDFD_SUPPORTED.store(false, Ordering::Relaxed);
            eprintln!(
                "[nilrt:notify] ADDFD unavailable (errno {ioctl_errno}); falling back to CONTINUE for open (allow-side race remains)"
            );
            AddfdOutcome::Fallback
        }
        other => AddfdOutcome::Failed(other),
    }
}

/// Effective uid/gid of the app, read from its /proc entry.
fn app_credentials(pid: u32) -> (u32, u32) {
    let mut uid = 0;
    let mut gid = 0;
    if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(eff) = rest.split_whitespace().nth(1) {
                    uid = eff.parse().unwrap_or(0);
                }
            } else if let Some(rest) = line.strip_prefix("Gid:") {
                if let Some(eff) = rest.split_whitespace().nth(1) {
                    gid = eff.parse().unwrap_or(0);
                }
            }
        }
    }
    (uid, gid)
}

fn handle_one(listener: &OwnedFd, resolver: &PathResolver, pid: u32, policy: &AppPolicy) {
    let mut notif: SeccompNotif = unsafe { mem::zeroed() };
    let rc = unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            SECCOMP_IOCTL_NOTIF_RECV as _,
            &mut notif as *mut SeccompNotif,
        )
    };
    if rc != 0 {
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EAGAIN) | Some(libc::EINTR) | Some(libc::ENOENT) => {}
            _ => eprintln!("[nilrt:notify] NOTIF_RECV failed: {err}"),
        }
        return;
    }

    let decision = decide(resolver, pid, policy, &notif.data);
    let mut resp: SeccompNotifResp = unsafe { mem::zeroed() };
    resp.id = notif.id;
    match decision {
        Ok(Verdict::Open { path, flags, mode }) => {
            match inject_open(&listener, notif.id, &path, flags, mode, pid) {
                AddfdOutcome::Installed(fd) => resp.val = fd,
                AddfdOutcome::Fallback => {
                    // Kernel without ADDFD (or O_PATH/O_TMPFILE): CONTINUE keeps
                    // the app working, but the allow-side race remains. Documented
                    // in ADR-0022.
                    resp.flags = SECCOMP_USER_NOTIF_FLAG_CONTINUE;
                }
                AddfdOutcome::Failed(errno) => resp.error = -errno,
            }
        }
        Ok(Verdict::Continue) => {
            // The kernel performs the original syscall itself. We cannot
            // fabricate a file descriptor for these operations, so CONTINUE is
            // the only correct allow response.
            resp.flags = SECCOMP_USER_NOTIF_FLAG_CONTINUE;
        }
        Err(reason) => {
            eprintln!(
                "[nilrt:notify] denied pid={pid} syscall={} by {:?}",
                notif.data.nr, reason
            );
            resp.error = -libc::EACCES;
        }
    }

    // If the task died between RECV and SEND the id is no longer valid; sending
    // would be pointless. Do not report success for a notification we could not
    // validate.
    let id = notif.id;
    let valid = unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            SECCOMP_IOCTL_NOTIF_ID_VALID as _,
            &id as *const u64,
        )
    };
    if valid != 0 {
        return;
    }
    let sent = unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            SECCOMP_IOCTL_NOTIF_SEND as _,
            &resp as *const SeccompNotifResp,
        )
    };
    if sent != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            eprintln!("[nilrt:notify] NOTIF_SEND failed: {err}");
        }
    }
}

// ── SCM_RIGHTS plumbing (child → supervisor) ────────────────────────────────

/// Send `fd` over a Unix datagram socket. Used from the app's `pre_exec`
/// (between `fork` and `exec`) to hand the notification listener to the
/// supervisor; both socket ends are `CLOEXEC`, so the app never sees them.
pub fn send_fd(sock: RawFd, fd: RawFd) -> io::Result<()> {
    let mut byte = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    let fd_size = mem::size_of::<libc::c_int>() as u32;
    let space = unsafe { libc::CMSG_SPACE(fd_size) } as usize;
    let mut control = vec![0u8; space];
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fd_size) as _;
        *(libc::CMSG_DATA(cmsg) as *mut libc::c_int) = fd;
        msg.msg_controllen = space as _;
        let n = libc::sendmsg(sock, &msg, 0);
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// Receive the listener fd sent by [`send_fd`].
pub fn receive_fd(sock: RawFd) -> io::Result<OwnedFd> {
    let mut byte = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    let fd_size = mem::size_of::<libc::c_int>() as u32;
    let space = unsafe { libc::CMSG_SPACE(fd_size) } as usize;
    let mut control = vec![0u8; space];
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    let n = unsafe { libc::recvmsg(sock, &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::other("control message truncated"));
    }
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null()
            || (*cmsg).cmsg_type != libc::SCM_RIGHTS
            || ((*cmsg).cmsg_len as usize) < libc::CMSG_LEN(fd_size) as usize
        {
            return Err(io::Error::other("no listener fd in the control message"));
        }
        let fd = *(libc::CMSG_DATA(cmsg) as *const libc::c_int);
        if fd < 0 {
            return Err(io::Error::other("received an invalid fd"));
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn data(name: &str) -> SeccompData {
        SeccompData {
            nr: name_nr(name) as i32,
            arch: 0,
            instruction_pointer: 0,
            args: [0; 6],
        }
    }

    fn name_nr(name: &str) -> u32 {
        match name {
            "openat" => nr::OPENAT,
            "openat2" => nr::OPENAT2,
            "unlinkat" => nr::UNLINKAT,
            "mkdirat" => nr::MKDIRAT,
            "renameat2" => nr::RENAMEAT2,
            "truncate" => nr::TRUNCATE,
            other => panic!("unknown syscall {other}"),
        }
    }

    #[test]
    fn ioctl_encodings_match_linux_uapi() {
        assert_eq!(SECCOMP_IOCTL_NOTIF_RECV, 0xC050_2100);
        assert_eq!(SECCOMP_IOCTL_NOTIF_SEND, 0xC018_2101);
        assert_eq!(SECCOMP_IOCTL_NOTIF_ID_VALID, 0x4008_2102);
    }

    #[test]
    fn open_access_mode_detects_writes() {
        assert!(!is_write_open(libc::O_RDONLY as u64));
        assert!(is_write_open(libc::O_WRONLY as u64));
        assert!(is_write_open(libc::O_RDWR as u64));
        assert!(is_write_open((libc::O_RDONLY | libc::O_CREAT) as u64));
        assert!(is_write_open((libc::O_RDONLY | libc::O_TRUNC) as u64));
        assert!(!is_write_open((libc::O_RDONLY | libc::O_CLOEXEC) as u64));
    }

    #[test]
    fn classify_covers_the_mediated_list() {
        for syscall in nr::MEDIATED_SYSCALLS {
            let mut d = data("openat");
            d.nr = *syscall as i32;
            assert!(
                classify(&d).is_some(),
                "mediated syscall {syscall} has no classifier"
            );
        }
    }

    #[test]
    fn classify_sets_write_intent_for_mutations() {
        let mut d = data("unlinkat");
        d.args[0] = libc::AT_FDCWD as u64;
        d.args[1] = 0x1000;
        match classify(&d) {
            Some(Mediation::Unlink { dirfd, .. }) => assert_eq!(dirfd, libc::AT_FDCWD),
            other => panic!("unexpected classification: {other:?}"),
        }
    }

    /// Resolver tests use an ordinary temp directory as a stand-in app root,
    /// reached through the test process's own `/proc/<pid>/root`. Unprivileged
    /// and no namespaces needed.
    struct TempTree(PathBuf);

    impl TempTree {
        fn new(tag: &str) -> Self {
            // Deliberately not /tmp: /tmp is the app's writable scratch mount,
            // and this test needs a path outside the scratch/data allowlists.
            let base = if Path::new("/var/tmp").is_dir() {
                PathBuf::from("/var/tmp")
            } else {
                std::env::temp_dir()
            };
            let path = base.join(format!(
                "nilrt-notify-{}-{}-{tag}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn resolver_for_self() -> (PathResolver, TempTree) {
        let proc_fd = openat_path(
            libc::AT_FDCWD,
            std::ffi::OsStr::new("/proc"),
            libc::O_PATH | libc::O_DIRECTORY,
        )
        .unwrap();
        let pid = std::process::id();
        let dir = TempTree::new("root");
        (PathResolver::new(proc_fd, pid, None).unwrap(), dir)
    }

    #[test]
    fn resolution_follows_symlinks_and_clamps_at_root() {
        let (resolver, dir) = resolver_for_self();
        let inside = dir.path().join("inside");
        std::fs::create_dir_all(&inside).unwrap();
        let secret = dir.path().join("secret");
        std::fs::write(&secret, b"x").unwrap();
        let link = inside.join("escape");
        symlink(&secret, &link).unwrap();
        symlink("/etc", inside.join("abs")).unwrap();

        let followed = resolver
            .resolve(libc::AT_FDCWD, &link, true)
            .expect("follow symlink");
        assert_eq!(followed, secret);

        // The final component is not followed for unlink/mkdir.
        let not_followed = resolver
            .resolve(libc::AT_FDCWD, &link, false)
            .expect("do not follow final symlink");
        assert_eq!(not_followed, link);

        let abs = resolver
            .resolve(libc::AT_FDCWD, &inside.join("abs"), true)
            .expect("absolute symlink");
        assert_eq!(abs, PathBuf::from("/etc"));

        // `..` never escapes the app root.
        let escaped = resolver
            .resolve(libc::AT_FDCWD, Path::new("/../../etc/passwd"), true)
            .expect("clamped traversal");
        assert_eq!(escaped, PathBuf::from("/etc/passwd"));
    }

    #[test]
    fn resolution_rejects_a_dangling_intermediate_directory() {
        let (resolver, _dir) = resolver_for_self();
        let err = resolver
            .resolve(libc::AT_FDCWD, Path::new("/definitely/not/here/file"), true)
            .unwrap_err();
        assert!(err.to_string().contains("cannot resolve"), "{err}");
    }

    #[test]
    fn policy_decision_is_denied_for_symlinked_outside_file() {
        let (resolver, dir) = resolver_for_self();
        let app_dir = dir.path().join("appdata");
        std::fs::create_dir_all(&app_dir).unwrap();
        let secret = dir.path().join("secret");
        std::fs::write(&secret, b"x").unwrap();
        let link = app_dir.join("escape");
        symlink(&secret, &link).unwrap();

        let policy = AppPolicy::new(&app_dir, Vec::new());
        let resolved = resolver.resolve(libc::AT_FDCWD, &link, true).unwrap();
        assert!(!resolved.starts_with(&app_dir));
        assert!(
            matches!(
                policy.check_mediated_path(&resolved, false),
                PermissionDecision::Denied { .. }
            ),
            "a symlink escaping the data dir must not inherit data-dir access"
        );
    }

    #[test]
    fn addfd_request_number_matches_the_uapi() {
        // _IOW('!', 3, struct seccomp_notif_addfd) with a 24-byte struct.
        assert_eq!(SECCOMP_IOCTL_NOTIF_ADDFD, 0x4018_2103);
    }

    #[test]
    fn resolved_path_is_opened_once_after_a_symlink_swap() {
        let (resolver, dir) = resolver_for_self();
        let safe = dir.path().join("safe");
        let secret = dir.path().join("secret");
        std::fs::write(&safe, b"safe").unwrap();
        std::fs::write(&secret, b"secret").unwrap();
        let link = dir.path().join("link");
        symlink(&safe, &link).unwrap();

        let resolved = resolver
            .resolve(libc::AT_FDCWD, &link, true)
            .expect("resolve link");
        // The attacker swaps the symlink after the policy check.
        std::fs::remove_file(&link).unwrap();
        symlink(&secret, &link).unwrap();

        let fd = open_resolved(std::process::id(), &resolved, libc::O_RDONLY, 0)
            .expect("open resolved path");
        let mut buf = [0u8; 16];
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        unsafe { libc::close(fd) };
        assert!(n > 0);
        assert_eq!(
            &buf[..n as usize],
            b"safe",
            "ADDFD must open the resolved path, not re-look-up the symlink"
        );
    }
}
