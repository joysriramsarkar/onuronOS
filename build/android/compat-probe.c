// build/android/compat-probe.c — kernel-contract probe for Android compatibility.
//
// This is a tiny static init used as the guest's PID 1 in QEMU. It answers the
// question ADR-0017 step 1–2 asks: does this kernel expose what a container-based
// Android compatibility layer needs, and can a supervised minimal image use it
// and shut down without leaking mounts?
//
// It prints machine-readable `PROBE:` lines and then powers off. It never
// pretends: every check prints OK or FAIL with errno, and the final verdict is
// READY only when all of them passed.
//
// Build (static, no libc dependencies at runtime):
//   gcc -static -O2 -Wall -o init compat-probe.c
//
// Checks:
//   1. binderfs mounts, binder-control ioctls a "binder" device into existence,
//      and that device opens.
//   2. cgroup v2 mounts and a child cgroup can be created/removed.
//   3. A mount namespace can be unshared, mounted into, and unmounted without
//      leaving the mount visible to the parent.
//
// Exit status is 0 when the verdict is READY, 1 otherwise (the harness reads
// the PROBE lines either way; power-off ends the boot).

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

#define BINDERFS_MAX_NAME 255

struct binderfs_device {
    char name[BINDERFS_MAX_NAME + 1];
    unsigned int major;
    unsigned int minor;
};

// From include/uapi/linux/android/binderfs.h (Linux 6.6): the control device
// ioctl is nr 1, not 3.
#define BINDER_CTL_ADD _IOWR('b', 1, struct binderfs_device)

static int failures = 0;

static void report(const char *key, int ok, const char *detail) {
    if (!ok) {
        failures++;
    }
    if (detail && *detail) {
        printf("PROBE: %s=%s:%s\n", key, ok ? "OK" : "FAIL", detail);
    } else {
        printf("PROBE: %s=%s\n", key, ok ? "OK" : "FAIL");
    }
    fflush(stdout);
}

static int make_dir(const char *path) {
    if (mkdir(path, 0755) == 0 || errno == EEXIST) {
        return 0;
    }
    return -1;
}

static void probe_binderfs(void) {
    const char *dir = "/dev/binderfs";
    make_dir("/dev");
    make_dir(dir);

    if (mount("binder", dir, "binder", 0, NULL) != 0) {
        char why[64];
        snprintf(why, sizeof(why), "mount errno=%d (%s)", errno, strerror(errno));
        report("binderfs_mount", 0, why);
        return;
    }
    report("binderfs_mount", 1, "");

    char control[64];
    snprintf(control, sizeof(control), "%s/binder-control", dir);
    int ctl = open(control, O_RDONLY | O_CLOEXEC);
    if (ctl < 0) {
        char why[64];
        snprintf(why, sizeof(why), "open control errno=%d (%s)", errno, strerror(errno));
        report("binder_control_open", 0, why);
        return;
    }
    report("binder_control_open", 1, "");

    struct binderfs_device device;
    memset(&device, 0, sizeof(device));
    strcpy(device.name, "binder");

    // `CONFIG_ANDROID_BINDER_DEVICES="binder"` makes binderfs create the device
    // at mount time; in that case BINDER_CTL_ADD reports EEXIST. Both are fine —
    // what matters is that the node can be opened.
    char node[64];
    snprintf(node, sizeof(node), "%s/binder", dir);
    int pre_existing = access(node, F_OK) == 0;
    int add_rc = ioctl(ctl, BINDER_CTL_ADD, &device);
    int created = (add_rc == 0) || (errno == EEXIST) || pre_existing;
    if (!created) {
        char why[64];
        snprintf(why, sizeof(why), "BINDER_CTL_ADD errno=%d (%s)", errno, strerror(errno));
        report("binder_device_create", 0, why);
        close(ctl);
        return;
    }
    report(
        "binder_device_create",
        1,
        pre_existing ? "already created at mount" : "created via BINDER_CTL_ADD"
    );

    int fd = open(node, O_RDWR | O_CLOEXEC);
    if (fd < 0) {
        char why[96];
        snprintf(why, sizeof(why), "open %s errno=%d (%s)", node, errno, strerror(errno));
        report("binder_device_open", 0, why);
        close(ctl);
        return;
    }
    report("binder_device_open", 1, "");
    close(fd);
    close(ctl);
}

static void probe_cgroup2(void) {
    make_dir("/sys");
    make_dir("/sys/fs");
    make_dir("/sys/fs/cgroup");
    if (mount("cgroup2", "/sys/fs/cgroup", "cgroup2", 0, NULL) != 0) {
        char why[64];
        snprintf(why, sizeof(why), "mount errno=%d (%s)", errno, strerror(errno));
        report("cgroup2", 0, why);
        return;
    }
    const char *child = "/sys/fs/cgroup/onuron-probe";
    make_dir(child);
    int created = 0;
    {
        char path[128];
        snprintf(path, sizeof(path), "%s/cgroup.procs", child);
        int fd = open(path, O_WRONLY | O_CLOEXEC);
        created = fd >= 0;
        if (fd >= 0) {
            close(fd);
        }
    }
    rmdir(child);
    report("cgroup2", created, created ? "" : "child cgroup could not be created");
}

static int count_mounts(void) {
    FILE *f = fopen("/proc/self/mountinfo", "r");
    if (!f) {
        return -1;
    }
    int lines = 0;
    int c;
    while ((c = fgetc(f)) != EOF) {
        if (c == '\n') {
            lines++;
        }
    }
    fclose(f);
    return lines;
}

static void probe_mount_namespace(void) {
    int before = count_mounts();
    if (unshare(CLONE_NEWNS) != 0) {
        char why[64];
        snprintf(why, sizeof(why), "unshare errno=%d (%s)", errno, strerror(errno));
        report("mount_namespace", 0, why);
        return;
    }
    make_dir("/tmp");
    if (mount("tmpfs", "/tmp", "tmpfs", 0, "size=1m") != 0) {
        char why[64];
        snprintf(why, sizeof(why), "mount tmpfs errno=%d (%s)", errno, strerror(errno));
        report("mount_namespace", 0, why);
        return;
    }
    int mounted = count_mounts();
    if (umount("/tmp") != 0) {
        char why[64];
        snprintf(why, sizeof(why), "umount errno=%d (%s)", errno, strerror(errno));
        report("mount_namespace", 0, why);
        return;
    }
    int after = count_mounts();
    int clean = mounted > 0 && after == before;
    char detail[96];
    snprintf(detail, sizeof(detail), "mounts before=%d during=%d after=%d", before, mounted, after);
    report("mount_namespace", clean, detail);
}

static void probe_pid_namespace(void) {
    if (unshare(CLONE_NEWPID) != 0) {
        char why[64];
        snprintf(why, sizeof(why), "unshare errno=%d (%s)", errno, strerror(errno));
        report("pid_namespace", 0, why);
        return;
    }
    pid_t pid = fork();
    if (pid < 0) {
        char why[64];
        snprintf(why, sizeof(why), "fork errno=%d (%s)", errno, strerror(errno));
        report("pid_namespace", 0, why);
        return;
    }
    if (pid == 0) {
        // A child of an unshared PID namespace is PID 1 there — the same shape
        // a container init gets.
        _exit(getpid() == 1 ? 0 : 3);
    }
    int status = 0;
    waitpid(pid, &status, 0);
    int ok = WIFEXITED(status) && WEXITSTATUS(status) == 0;
    report("pid_namespace", ok, ok ? "child became PID 1" : "child was not PID 1");
}

int main(void) {
    struct utsname uts;
    if (uname(&uts) == 0) {
        printf("PROBE: kernel=%s %s\n", uts.release, uts.machine);
    }
    make_dir("/proc");
    mount("proc", "/proc", "proc", 0, NULL);

    probe_binderfs();
    probe_cgroup2();
    probe_mount_namespace();
    probe_pid_namespace();

    printf("PROBE: failures=%d\n", failures);
    printf("PROBE: VERDICT=%s\n", failures == 0 ? "READY" : "NOT_READY");
    fflush(stdout);

    sync();
    reboot(RB_POWER_OFF);
    for (;;) {
        pause();
    }
}
