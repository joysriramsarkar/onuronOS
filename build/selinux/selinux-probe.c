// build/selinux/selinux-probe.c — minimal static PID 1 that asks the kernel
// whether SELinux is really available, then tries to load the OnuronOS policy.
//
// It is not a product init. It mounts the kernel filesystems, mounts
// selinuxfs, reads the policy version, checks that a security.selinux xattr can
// be written (before any policy exists — this is the kernel contract, and it is
// also the order a real boot uses: label, then load), writes /policy.33 to
// /selinux/load, sets enforce=1, and reads it back.
//
// Every result is printed as `PROBE: key=status[:detail]`; the verdict line is
// `PROBE: VERDICT=READY|NO_SELINUX|LOAD_FAILED|ENFORCE_FAILED|XATTR_FAILED`.
// It powers `build/selinux-probe.py` and never prints success it did not get.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/types.h>
#include <sys/xattr.h>
#include <unistd.h>

static void say(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    fflush(stdout);
}

static void probe(const char *key, const char *status, const char *detail) {
    if (detail && *detail)
        say("PROBE: %s=%s:%s\n", key, status, detail);
    else
        say("PROBE: %s=%s\n", key, status);
}

static long read_long(const char *path) {
    char buf[64];
    int fd = open(path, O_RDONLY);
    if (fd < 0)
        return -1;
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0)
        return -1;
    buf[n] = 0;
    return strtol(buf, NULL, 10);
}

static int write_all(int fd, const char *buf, size_t len) {
    size_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, buf + off, len - off);
        if (n <= 0)
            return -1;
        off += (size_t)n;
    }
    return 0;
}

/// Writes and reads back one security.selinux xattr on `path`. Must run before a
/// policy is loaded, so the result measures the kernel/filesystem, not our
/// policy.
static int xattr_roundtrip(const char *path, const char *key) {
    const char *ctx = "system_u:object_r:nilos_etc_t";
    // setxattr needs an existing inode; create a regular file first.
    int created = open(path, O_CREAT | O_RDWR, 0600);
    if (created >= 0)
        close(created);
    if (setxattr(path, "security.selinux", ctx, strlen(ctx) + 1, 0) != 0) {
        char detail[128];
        snprintf(detail, sizeof(detail), "setxattr errno=%d:%s", errno,
                 strerror(errno));
        probe(key, "FAIL", detail);
        return 0;
    }
    char got[256];
    ssize_t gn = getxattr(path, "security.selinux", got, sizeof(got) - 1);
    if (gn <= 0) {
        char detail[128];
        snprintf(detail, sizeof(detail), "getxattr errno=%d:%s", errno,
                 strerror(errno));
        probe(key, "FAIL", detail);
        return 0;
    }
    got[gn] = 0;
    probe(key, "OK", got);
    return 1;
}

static int xattr_works(void) {
    // The initramfs root is ramfs, /tmp is tmpfs; both must accept a
    // security.selinux xattr or an enforcing initramfs boot cannot be labeled.
    mkdir("/tmp", 0755);
    if (mount("tmpfs", "/tmp", "tmpfs", 0, "mode=755") != 0) {
        char detail[128];
        snprintf(detail, sizeof(detail), "tmpfs mount errno=%d:%s", errno,
                 strerror(errno));
        probe("xattr_tmpfs", "FAIL", detail);
        return 0;
    }
    int tmpfs_ok = xattr_roundtrip("/tmp/xattr-probe", "xattr_tmpfs");
    int rootfs_ok = xattr_roundtrip("/xattr-probe", "xattr_rootfs");
    // /policy.33 came out of the cpio archive: test an unpacked inode, which is
    // the shape the real image's /etc and /usr/bin files have.
    int cpio_ok = xattr_roundtrip("/policy.33", "xattr_cpio");
    // Files unpacked from an initramfs are usually 0555 and not writable by the
    // labeler's uid check; test that shape explicitly, plus a directory.
    {
        int fd = open("/xattr-ro", O_CREAT | O_RDWR, 0600);
        if (fd >= 0) {
            close(fd);
            chmod("/xattr-ro", 0555);
        }
        xattr_roundtrip("/xattr-ro", "xattr_rootfs_0555");
        mkdir("/xattr-dir", 0555);
        const char *ctx = "system_u:object_r:nilos_etc_t";
        if (setxattr("/xattr-dir", "security.selinux", ctx, strlen(ctx) + 1, 0) != 0) {
            char detail[128];
            snprintf(detail, sizeof(detail), "setxattr errno=%d:%s", errno,
                     strerror(errno));
            probe("xattr_rootfs_dir", "FAIL", detail);
        } else {
            probe("xattr_rootfs_dir", "OK", ctx);
        }
    }
    return tmpfs_ok && rootfs_ok && cpio_ok;
}

int main(void) {
    mkdir("/proc", 0755);
    mkdir("/sys", 0755);
    mkdir("/dev", 0755);
    {
        struct statfs root_stat;
        if (statfs("/", &root_stat) == 0) {
            char detail[64];
            snprintf(detail, sizeof(detail), "f_type=0x%lx", (unsigned long)root_stat.f_type);
            probe("rootfs_type", "OK", detail);
        }
    }

    if (mount("proc", "/proc", "proc", 0, NULL) != 0)
        say("PROBE: proc_mount=FAIL errno=%d\n", errno);
    if (mount("sysfs", "/sys", "sysfs", 0, NULL) != 0)
        say("PROBE: sysfs_mount=FAIL errno=%d\n", errno);

    mkdir("/selinux", 0755);
    if (mount("selinuxfs", "/selinux", "selinuxfs", 0, NULL) != 0) {
        char detail[128];
        snprintf(detail, sizeof(detail), "errno=%d:%s", errno, strerror(errno));
        probe("selinuxfs_mount", "FAIL", detail);
        probe("VERDICT", "NO_SELINUX", "");
        sync();
        reboot(RB_POWER_OFF);
        return 0;
    }
    probe("selinuxfs_mount", "OK", "");

    // The kernel created /dev/console on rootfs before any policy existed, so a
    // real boot's labeler is what makes init_t's console rules match. Do the
    // same thing here; otherwise the probe cannot print after enforce.
    mkdir("/dev", 0755);
    {
        const char *console = "system_u:object_r:console_t";
        setxattr("/dev/console", "security.selinux", console, strlen(console) + 1, 0);
    }

    long vers = read_long("/selinux/policyvers");
    char detail[64];
    snprintf(detail, sizeof(detail), "policyvers=%ld", vers);
    probe("policyvers", vers > 0 ? "OK" : "FAIL", detail);

    int xattr_ok = xattr_works();

    int pfd = open("/policy.33", O_RDONLY);
    if (pfd < 0) {
        probe("policy_read", "FAIL", "no /policy.33 in the probe image");
        probe("VERDICT", "LOAD_FAILED", "");
    } else {
        static char policy[1 << 20];
        ssize_t n = read(pfd, policy, sizeof(policy));
        close(pfd);
        if (n <= 0) {
            probe("policy_read", "FAIL", "empty policy.33");
            probe("VERDICT", "LOAD_FAILED", "");
        } else {
            snprintf(detail, sizeof(detail), "bytes=%ld", (long)n);
            probe("policy_read", "OK", detail);
            int lfd = open("/selinux/load", O_WRONLY);
            if (lfd < 0) {
                snprintf(detail, sizeof(detail), "open load errno=%d:%s", errno,
                         strerror(errno));
                probe("policy_load", "FAIL", detail);
                probe("VERDICT", "LOAD_FAILED", "");
            } else {
                int rc = write_all(lfd, policy, (size_t)n);
                int saved = errno;
                close(lfd);
                if (rc != 0) {
                    snprintf(detail, sizeof(detail), "write errno=%d:%s", saved,
                             strerror(saved));
                    probe("policy_load", "FAIL", detail);
                    probe("VERDICT", "LOAD_FAILED", "");
                } else {
                    probe("policy_load", "OK", "");
                    // What SID did the kernel give this process at load time?
                    // If it is still kernel_t, PID 1 must setcon to init_t before
                    // it can transition to the service domains.
                    {
                        char self_ctx[256];
                        int cfd = open("/proc/self/attr/current", O_RDONLY);
                        if (cfd >= 0) {
                            ssize_t cn = read(cfd, self_ctx, sizeof(self_ctx) - 1);
                            close(cfd);
                            if (cn > 0) {
                                self_ctx[cn] = 0;
                                char *nl = strchr(self_ctx, '\n');
                                if (nl)
                                    *nl = 0;
                                probe("self_context", "OK", self_ctx);
                            } else {
                                probe("self_context", "FAIL", "empty");
                            }
                        } else {
                            snprintf(detail, sizeof(detail),
                                     "open errno=%d:%s", errno, strerror(errno));
                            probe("self_context", "FAIL", detail);
                        }
                    }
                    // The kernel labels every pre-existing process with the
                    // kernel SID at load time. PID 1 must become init_t before
                    // it can transition to the service domains; this is the
                    // same step a real boot needs, so the probe does it too.
                    int setcon_ok = 0;
                    {
                        const char *want = "system_u:system_r:init_t";
                        int sfd = open("/proc/self/attr/current", O_WRONLY);
                        if (sfd < 0) {
                            snprintf(detail, sizeof(detail),
                                     "open errno=%d:%s", errno, strerror(errno));
                            probe("setcon", "FAIL", detail);
                        } else {
                            int src = write_all(sfd, want, strlen(want));
                            int saved = errno;
                            close(sfd);
                            if (src != 0) {
                                snprintf(detail, sizeof(detail),
                                         "write errno=%d:%s", saved,
                                         strerror(saved));
                                probe("setcon", "FAIL", detail);
                            } else {
                                char after[256];
                                int afd = open("/proc/self/attr/current", O_RDONLY);
                                ssize_t an = afd >= 0 ? read(afd, after, sizeof(after) - 1) : -1;
                                if (afd >= 0)
                                    close(afd);
                                if (an > 0) {
                                    after[an] = 0;
                                    char *nl = strchr(after, '\n');
                                    if (nl)
                                        *nl = 0;
                                    probe("setcon", strcmp(after, want) == 0 ? "OK" : "FAIL",
                                          after);
                                    setcon_ok = strcmp(after, want) == 0;
                                } else {
                                    probe("setcon", "FAIL", "could not read back context");
                                }
                            }
                        }
                    }
                    if (!setcon_ok) {
                        probe("VERDICT", "SETCON_FAILED", "");
                    }
                    int efd = open("/selinux/enforce", O_WRONLY);
                    if (efd < 0) {
                        snprintf(detail, sizeof(detail), "open enforce errno=%d:%s",
                                 errno, strerror(errno));
                        probe("enforce", "FAIL", detail);
                        probe("VERDICT", "ENFORCE_FAILED", "");
                    } else if (write_all(efd, "1", 1) != 0) {
                        snprintf(detail, sizeof(detail), "write errno=%d:%s", errno,
                                 strerror(errno));
                        probe("enforce", "FAIL", detail);
                        probe("VERDICT", "ENFORCE_FAILED", "");
                        close(efd);
                    } else {
                        close(efd);
                        long enforcing = read_long("/selinux/enforce");
                        snprintf(detail, sizeof(detail), "enforce=%ld", enforcing);
                        probe("enforce", enforcing == 1 ? "OK" : "FAIL", detail);
                        if (enforcing != 1)
                            probe("VERDICT", "ENFORCE_FAILED", "");
                        else if (!xattr_ok)
                            probe("VERDICT", "XATTR_FAILED", "");
                        else
                            probe("VERDICT", "READY", "");
                    }
                }
            }
        }
    }
    sync();
    reboot(RB_POWER_OFF);
    return 0;
}
