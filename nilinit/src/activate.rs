// nilinit/src/activate.rs — On-demand socket activation listener
use std::collections::HashMap;
#[cfg(unix)]
use std::os::unix::net::UnixListener;

/// Label the next socket this process creates (`/proc/self/attr/sockcreate`),
/// or clear the label with `None`.
///
/// A listener created by PID 1 carries PID 1's SID unless it is labelled at
/// creation. Handing an `init_t` socket to a confined daemon makes its
/// `accept()` a cross-domain operation that SELinux denies, so the socket type
/// is part of the activation contract, not a cosmetic label.
#[cfg(unix)]
fn set_socket_label(label: Option<&str>) -> std::io::Result<()> {
    use std::io::Write;
    let value = match label {
        Some(ctx) => format!("{ctx}\0"),
        None => "\0".to_string(),
    };
    // `fs::write` opens with O_CREAT|O_TRUNC, and the truncate on a procfs
    // attribute makes the kernel take the `CAP_DAC_OVERRIDE` path (an audit
    // denial for PID 1). libselinux opens it write-only, so do the same.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open("/proc/self/attr/sockcreate")?;
    file.write_all(value.as_bytes())
}

#[cfg(not(unix))]
fn set_socket_label(_label: Option<&str>) -> std::io::Result<()> {
    Ok(())
}

pub struct SocketActivationManager {
    #[cfg(unix)]
    listeners: HashMap<String, UnixListener>,
    #[cfg(not(unix))]
    listeners: HashMap<String, ()>,
    #[cfg(unix)]
    paths: HashMap<String, String>,
}

impl SocketActivationManager {
    pub fn new() -> Self {
        Self {
            listeners: HashMap::new(),
            #[cfg(unix)]
            paths: HashMap::new(),
        }
    }

    pub fn register(
        &mut self,
        service_name: &str,
        socket_path: &str,
        socket_label: Option<&str>,
    ) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(socket_path);
            if let Some(label) = socket_label {
                // A failed label is reported, not swallowed: the daemon would
                // otherwise inherit an `init_t` listener and deny on accept.
                set_socket_label(Some(label)).map_err(|e| {
                    std::io::Error::new(
                        e.kind(),
                        format!("sockcreate {label} for {service_name}: {e}"),
                    )
                })?;
            }
            let bound = UnixListener::bind(socket_path);
            // Always clear, even when the bind failed, or every socket created
            // later in this process would inherit the service's label.
            if socket_label.is_some() {
                if let Err(e) = set_socket_label(None) {
                    eprintln!(
                        "[nilinit:activate] could not clear sockcreate for {}: {}",
                        service_name, e
                    );
                }
            }
            let listener = bound?;
            // PID 1's umask makes the socket 0700 root; peer-cred policy (not
            // DAC mode) is the authorization layer (ADR-0044).
            nilsd::make_socket_connectable(socket_path);
            listener.set_nonblocking(true)?;
            self.paths
                .insert(service_name.to_string(), socket_path.to_string());
            self.listeners.insert(service_name.to_string(), listener);
        }
        #[cfg(not(unix))]
        {
            let _ = socket_label;
            self.listeners.insert(service_name.to_string(), ());
        }
        println!(
            "[nilinit:activate] Registered socket activation for {} at {}",
            service_name, socket_path
        );
        Ok(())
    }

    pub fn path(&self, service_name: &str) -> Option<&str> {
        #[cfg(unix)]
        {
            self.paths.get(service_name).map(|s| s.as_str())
        }
        #[cfg(not(unix))]
        {
            let _ = service_name;
            None
        }
    }

    pub fn check_pending(&self) -> Vec<String> {
        #[allow(unused_mut)]
        let mut pending = Vec::new();
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            for (name, listener) in &self.listeners {
                let mut pfd = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ret = unsafe { libc::poll(&mut pfd, 1, 0) };
                if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                    pending.push(name.clone());
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = &pending;
        }
        pending
    }

    #[allow(dead_code)]
    pub fn is_registered(&self, service_name: &str) -> bool {
        self.listeners.contains_key(service_name)
    }

    pub fn get_raw_fd(&self, service_name: &str) -> Option<i32> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            self.listeners.get(service_name).map(|l| l.as_raw_fd())
        }
        #[cfg(not(unix))]
        {
            let _ = service_name;
            None
        }
    }
}
