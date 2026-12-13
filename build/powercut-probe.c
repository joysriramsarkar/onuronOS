// build/powercut-probe.c — QEMU guest init for the real power-cut matrix.
//
// Not part of the product image. It boots as PID 1, mounts a real ext4 disk at
// /data, and drives the *actual* `nilupd` binary built with the `powercut`
// feature:
//
//   pc_phase=apply  pc_crash=<Point>  -> nilupd apply-payload /data/payload
//                                        (halts at the point; the host SIGKILLs
//                                         QEMU so the page cache is lost)
//   pc_phase=verify                   -> nilupd check-slot A / B, print ACTIVE
//   pc_phase=downgrade                -> apply payload, roll back, tamper
//                                        slot B's recorded boot digest,
//                                        roll back again (must be refused)
//
// The harness asserts that after every crash the active slot is complete.
// Alpine's ext4/virtio_blk support is modular, so the initramfs carries the
// modloop modules and loads them before /dev/vda exists.

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#define LINUX_REBOOT_MAGIC1 0xfee1dead
#define LINUX_REBOOT_MAGIC2 672274793
#define LINUX_REBOOT_CMD_POWER_OFF 0x4321fedc

static const char *INSTALL_ROOT = "/data/onuron/system";
static const char *PAYLOAD_DIR = "/data/payload";

static void poweroff(void) {
    sync();
    syscall(SYS_reboot, LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2,
            LINUX_REBOOT_CMD_POWER_OFF, NULL);
}

static void finish(int code) {
    fflush(stdout);
    fflush(stderr);
    poweroff();
    _exit(code);
}

static void say(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    fflush(stdout);
}

static void load_module(const char *name) {
    char path[256];
    snprintf(path, sizeof(path), "/lib/modules/storage/%s", name);
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return;
    int rc = (int)syscall(SYS_finit_module, fd, "", 0);
    if (rc < 0 && errno != EEXIST)
        fprintf(stderr, "finit_module %s: %s\n", name, strerror(errno));
    close(fd);
}

static void load_storage_modules(void) {
    static const char *mods[] = {
        "virtio_blk.ko", "crc32c_generic.ko", "libcrc32c.ko", "crc16.ko",
        "mbcache.ko", "jbd2.ko", "ext4.ko",
    };
    for (size_t i = 0; i < sizeof(mods) / sizeof(mods[0]); i++)
        load_module(mods[i]);
}

static char *cmdline_value(const char *key) {
    static char line[4096];
    int fd = open("/proc/cmdline", O_RDONLY);
    if (fd < 0) return NULL;
    ssize_t n = read(fd, line, sizeof(line) - 1);
    close(fd);
    if (n <= 0) return NULL;
    line[n] = 0;
    size_t klen = strlen(key);
    char *p = line;
    while ((p = strstr(p, key)) != NULL) {
        if (p == line || p[-1] == ' ') {
            char *v = p + klen;
            if (*v == '=') {
                v++;
                char *end = strchr(v, ' ');
                if (end) *end = 0;
                char *copy = strdup(v);
                if (copy) copy[strcspn(copy, "\r\n")] = 0;
                return copy;
            }
        }
        p += klen;
    }
    return NULL;
}

static int run(char *const argv[], const char *crash) {
    pid_t pid = fork();
    if (pid == 0) {
        if (crash && *crash) setenv("NILUPD_CRASH_AT", crash, 1);
        execv(argv[0], argv);
        fprintf(stderr, "exec %s: %s\n", argv[0], strerror(errno));
        _exit(127);
    }
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) return 126;
    if (WIFEXITED(status)) return WEXITSTATUS(status);
    return 128 + WTERMSIG(status);
}

// Rewrite the boot_content_digest value in a slot's meta.json
// (same-length in-place hex flip) and fsync. The digest stays
// 64-hex-shaped, so only nilupd's recorded-digest comparison can
// catch it — that refusal is the downgrade scenario under test.
static int tamper_boot_digest(const char *slot) {
    char path[512];
    snprintf(path, sizeof(path), "%s/slots/%s/meta.json", INSTALL_ROOT, slot);
    int fd = open(path, O_RDWR);
    if (fd < 0) return 0;
    struct stat st;
    if (fstat(fd, &st) < 0 || st.st_size <= 0 || st.st_size > 65536) {
        close(fd);
        return 0;
    }
    char *buf = malloc(st.st_size);
    if (!buf) {
        close(fd);
        return 0;
    }
    if (read(fd, buf, st.st_size) != st.st_size) {
        free(buf);
        close(fd);
        return 0;
    }
    char *key = strstr(buf, "\"boot_content_digest\"");
    char *val = key ? strchr(key, ':') : NULL;
    val = val ? strchr(val, '"') : NULL;
    if (!val) {
        free(buf);
        close(fd);
        return 0;
    }
    val++;
    if (val + 64 > buf + st.st_size || memchr(val, '"', 64) != NULL) {
        free(buf);
        close(fd);
        return 0;
    }
    memset(val, val[0] == 'f' ? '0' : 'f', 64);
    int ok = (pwrite(fd, buf, st.st_size, 0) == st.st_size) && (fsync(fd) == 0);
    free(buf);
    close(fd);
    return ok ? 1 : 0;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    mkdir("/proc", 0755);
    mkdir("/sys", 0755);
    mkdir("/dev", 0755);
    mkdir("/data", 0755);
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    mount("proc", "/proc", "proc", 0, NULL);
    mount("sysfs", "/sys", "sysfs", 0, NULL);
    load_storage_modules();

    for (int i = 0; i < 50 && access("/dev/vda", F_OK) != 0; i++) usleep(100000);
    if (mount("/dev/vda", "/data", "ext4", 0, "") < 0) {
        say("PROBE: FAIL mount ext4: %s\n", strerror(errno));
        finish(1);
    }

    const char *phase = cmdline_value("pc_phase");
    if (!phase) phase = "verify";
    const char *crash = cmdline_value("pc_crash");
    say("PROBE: phase=%s crash=%s\n", phase, crash ? crash : "-");

    if (strcmp(phase, "apply") == 0) {
        char *argv[] = {"/bin/nilupd", "apply-payload", (char *)PAYLOAD_DIR, NULL};
        int rc = run(argv, crash);
        say("APPLY_RC=%d\n", rc);
        finish(rc == 0 ? 0 : 1);
    }

    if (strcmp(phase, "downgrade") == 0) {
        char *apply_argv[] = {"/bin/nilupd", "apply-payload", (char *)PAYLOAD_DIR, NULL};
        int rc = run(apply_argv, NULL);
        say("DOWNGRADE_APPLY_RC=%d\n", rc);
        char *rollback_argv[] = {"/bin/nilupd", "rollback", NULL};
        rc = run(rollback_argv, NULL);
        say("DOWNGRADE_ROLLBACK1_RC=%d\n", rc);
        int tampered = tamper_boot_digest("B");
        say("DOWNGRADE_TAMPER=%d\n", tampered);
        rc = run(rollback_argv, NULL);
        say("DOWNGRADE_ROLLBACK2_RC=%d\n", rc);
        char active[16] = {0};
        char path[256];
        snprintf(path, sizeof(path), "%s/active", INSTALL_ROOT);
        int fd = open(path, O_RDONLY);
        if (fd >= 0) {
            ssize_t n = read(fd, active, sizeof(active) - 1);
            close(fd);
            if (n > 0) active[n] = 0;
        }
        say("ACTIVE=%s\n", active[0] ? active : "?");
        finish(0);
    }

    // verify phase
    char active[16] = {0};
    char path[256];
    snprintf(path, sizeof(path), "%s/active", INSTALL_ROOT);
    int fd = open(path, O_RDONLY);
    if (fd >= 0) {
        ssize_t n = read(fd, active, sizeof(active) - 1);
        close(fd);
        if (n > 0) active[n] = 0;
    }
    say("ACTIVE=%s\n", active[0] ? active : "?");

    char *check_a[] = {"/bin/nilupd", "check-slot", "A", NULL};
    char *check_b[] = {"/bin/nilupd", "check-slot", "B", NULL};
    int ra = run(check_a, NULL);
    say("CHECK_A=%d\n", ra);
    int rb = run(check_b, NULL);
    say("CHECK_B=%d\n", rb);
    finish(0);
}
