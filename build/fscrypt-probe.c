// build/fscrypt-probe.c — QEMU guest init for the fscrypt v2 / nilkeyd gate.
//
// This is not part of the product image. It boots as PID 1, mounts a real
// ext4-with-encrypt disk, then drives the *actual* `nilkeyd` binary:
//
//   nilkeyd init        (PIN -> wrapped master key record)
//   nilkeyd fscrypt     (master key -> FS_IOC_ADD_ENCRYPTION_KEY + policy)
//   write /data/user/probe.txt
//   unmount + remount   (kernel keyring is dropped)
//   wrong PIN must fail and leave the file locked
//   correct PIN must make it readable; a second apply is idempotent
//   nilkeyd fscrypt lock while a file is open -> reported "still resident",
//                         exit 1, data stays readable
//   nilkeyd fscrypt lock -> key evicted; open() of the file must now fail
//   lock again           -> idempotent "already locked" success
//   correct PIN again    -> key re-derived, file readable again
//
// PROBE: READY -> exit 0, PROBE: SKIP -> 77 (kernel/filesystem lacks fscrypt),
// anything else -> 1. The harness parses the serial console, not the panic code.
//
// Two traps this probe encodes (both bit the first run):
//   * FS_IOC_SET_ENCRYPTION_POLICY is encoded against the 12-byte v1 policy
//     struct even when a v2 policy is passed; encoding it with sizeof(v2)
//     yields ENOTTY.
//   * Alpine's ext4/virtio_blk support is modular, so the initramfs must carry
//     the modloop modules and load them before /dev/vda exists.

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#define KEY_LEN 64
#define ID_LEN 16

/* musl-gcc does not ship <linux/reboot.h>; these are the stable UAPI values. */
#define LINUX_REBOOT_MAGIC1 0xfee1dead
#define LINUX_REBOOT_MAGIC2 672274793
#define LINUX_REBOOT_CMD_POWER_OFF 0x4321fedc

struct fscrypt_key_specifier {
    unsigned int type;
    unsigned int reserved;
    unsigned char u[32];
};
struct fscrypt_add_key_arg {
    struct fscrypt_key_specifier key_spec;
    unsigned int raw_size;
    unsigned int key_id;
    unsigned int flags;
    unsigned int reserved[7];
    unsigned char raw[];
};
struct fscrypt_policy_v2 {
    unsigned char version;
    unsigned char contents_encryption_mode;
    unsigned char filenames_encryption_mode;
    unsigned char flags;
    unsigned char log2_data_unit_size;
    unsigned char reserved[3];
    unsigned char master_key_identifier[ID_LEN];
};

#define ADD_KEY_HEADER 80
#define POLICY_V2_SIZE 24

/* build/mkinitramfs.py marks bin/ executables; a root-level file would be 0644. */
static const char *NILKEYD = "/bin/nilkeyd";
static const char *RECORD = "/rec.json";
static const char *SECRET = "/sec.key";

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

static int run(char *const argv[]) {
    pid_t pid = fork();
    if (pid == 0) {
        execv(argv[0], argv);
        fprintf(stderr, "exec %s: %s\n", argv[0], strerror(errno));
        _exit(127);
    }
    if (pid < 0) return 126;
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) return 125;
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128;
}

static int add_probe_key(int fd) {
    unsigned char buf[ADD_KEY_HEADER + KEY_LEN];
    memset(buf, 0, sizeof(buf));
    struct fscrypt_key_specifier *spec = (struct fscrypt_key_specifier *)buf;
    spec->type = 2; /* FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER */
    unsigned int *raw_size = (unsigned int *)(buf + sizeof(*spec));
    *raw_size = KEY_LEN;
    for (int i = 0; i < KEY_LEN; i++) buf[ADD_KEY_HEADER + i] = (unsigned char)(i + 1);
    return ioctl(fd, _IOWR('f', 23, struct fscrypt_add_key_arg), buf);
}

/* Legacy v1 policy (12 bytes): version byte 0, 8-byte key descriptor at
 * offset 4. The descriptor is userspace-chosen, so the key must be added
 * with a DESCRIPTOR key specifier (type 1, root-only) before the policy
 * can be set. This is the on-disk shape pre-v2 Android/older fscrypt
 * directories still carry; nilkeyd lock must evict it too (P1-3.2). */
struct fscrypt_policy_v1_probe {
    unsigned char version; /* FSCRYPT_POLICY_V1 = 0 */
    unsigned char contents_encryption_mode;
    unsigned char filenames_encryption_mode;
    unsigned char flags;
    unsigned char master_key_descriptor[8];
};

static int add_descriptor_key(int fd, const unsigned char desc[8]) {
    unsigned char buf[ADD_KEY_HEADER + KEY_LEN];
    memset(buf, 0, sizeof(buf));
    struct fscrypt_key_specifier *spec = (struct fscrypt_key_specifier *)buf;
    spec->type = 1; /* FSCRYPT_KEY_SPEC_TYPE_DESCRIPTOR */
    memcpy(spec->u, desc, 8);
    unsigned int *raw_size = (unsigned int *)(buf + sizeof(*spec));
    *raw_size = KEY_LEN;
    for (int i = 0; i < KEY_LEN; i++)
        buf[ADD_KEY_HEADER + i] = (unsigned char)(0xA0 + i);
    return ioctl(fd, _IOWR('f', 23, struct fscrypt_add_key_arg), buf);
}

static int set_v1_policy(int fd, const unsigned char desc[8]) {
    struct fscrypt_policy_v1_probe pol;
    memset(&pol, 0, sizeof(pol));
    pol.version = 0;
    pol.contents_encryption_mode = 1;  /* AES-256-XTS */
    pol.filenames_encryption_mode = 4; /* AES-256-CTS */
    pol.flags = 0;
    memcpy(pol.master_key_descriptor, desc, 8);
    return ioctl(fd, _IOR('f', 19, struct fscrypt_policy_v1_probe), &pol);
}

static int run_nilkeyd_at(const char *sub, const char *pin, const char *dir,
                           const char *record, const char *secret) {
    char *argv[12];
    int n = 0;
    argv[n++] = (char *)NILKEYD;
    argv[n++] = (char *)sub;
    if (dir) {
        argv[n++] = (char *)"--dir";
        argv[n++] = (char *)dir;
    }
    argv[n++] = (char *)"--record";
    argv[n++] = (char *)record;
    argv[n++] = (char *)"--device-secret";
    argv[n++] = (char *)secret;
    argv[n++] = (char *)"--pin";
    argv[n++] = (char *)pin;
    argv[n] = NULL;
    int rc = run(argv);
    say("PROBE: nilkeyd %s -> exit %d\n", sub, rc);
    return rc;
}

static int run_nilkeyd(const char *sub, const char *pin, const char *dir) {
    return run_nilkeyd_at(sub, pin, dir, RECORD, SECRET);
}

/// `nilkeyd fscrypt lock [--dir <dir>]`: no PIN, evicts the key of each target.
static int run_nilkeyd_lock(const char *dir) {
    char *argv[8];
    int n = 0;
    argv[n++] = (char *)NILKEYD;
    argv[n++] = (char *)"fscrypt";
    argv[n++] = (char *)"lock";
    if (dir) {
        argv[n++] = (char *)"--dir";
        argv[n++] = (char *)dir;
    }
    argv[n] = NULL;
    int rc = run(argv);
    say("PROBE: nilkeyd fscrypt lock%s%s -> exit %d\n", dir ? " " : "",
        dir ? dir : "", rc);
    return rc;
}

/// `nilkeyd fscrypt lock` with the default user-data target list, as nilshell
/// calls it on an explicit lock (no --dir, no PIN).
static int run_nilkeyd_defaults_lock(void) {
    char *argv[4];
    int n = 0;
    argv[n++] = (char *)NILKEYD;
    argv[n++] = (char *)"fscrypt";
    argv[n++] = (char *)"lock";
    argv[n] = NULL;
    int rc = run(argv);
    say("PROBE: nilkeyd fscrypt lock (defaults) -> exit %d\n", rc);
    return rc;
}

/// Run with nilkeyd's default record/secret paths (on /data), as nilshell does
/// at unlock. This is the path that must survive a reboot.
static int run_nilkeyd_defaults(const char *sub, const char *pin, const char *dir) {
    char *argv[8];
    int n = 0;
    argv[n++] = (char *)NILKEYD;
    argv[n++] = (char *)sub;
    if (dir) {
        argv[n++] = (char *)"--dir";
        argv[n++] = (char *)dir;
    }
    argv[n++] = (char *)"--pin";
    argv[n++] = (char *)pin;
    argv[n] = NULL;
    int rc = run(argv);
    say("PROBE: nilkeyd %s (defaults) -> exit %d\n", sub, rc);
    return rc;
}

/// 0 = full single-boot test, 1 = write half of the reboot test, 2 = verify.
static int phase_mode(void) {
    char buf[2048] = {0};
    int fd = open("/proc/cmdline", O_RDONLY);
    if (fd < 0) return 0;
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0) return 0;
    if (strstr(buf, "onuron.fscrypt_phase=write")) return 1;
    if (strstr(buf, "onuron.fscrypt_phase=verify")) return 2;
    return 0;
}

/// Boot 1 of the reboot test: create the record and policy with the *default*
/// paths (/data/nilos), write a file, power off.
static void reboot_write_phase(void) {
    if (mkdir("/data/nilos", 0700) < 0 && errno != EEXIST) {
        say("PROBE: FAIL mkdir /data/nilos: %s\n", strerror(errno));
        finish(1);
    }
    if (run_nilkeyd_defaults("init", "1234", NULL) != 0) {
        say("PROBE: FAIL default-path init\n");
        finish(1);
    }
    // No --dir: exercise the same 10-directory default list nilshell uses.
    if (run_nilkeyd_defaults("fscrypt", "1234", NULL) != 0) {
        say("PROBE: FAIL default-path fscrypt (default target list)\n");
        finish(1);
    }
    int f = open("/data/user/reboot.txt", O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (f < 0) {
        say("PROBE: FAIL create reboot file: %s\n", strerror(errno));
        finish(1);
    }
    if (write(f, "reboot-secret", 13) != 13) {
        say("PROBE: FAIL write reboot file\n");
        finish(1);
    }
    close(f);
    sync();
    say("PROBE: READY fscrypt reboot-write phase\n");
    finish(0);
}

/// Boot 2 of the reboot test: the same disk must still be locked, then the same
/// PIN (and the persistent device secret) must unlock it.
static void reboot_verify_phase(void) {
    int f = open("/data/user/reboot.txt", O_RDONLY);
    if (f >= 0) {
        say("PROBE: FAIL reboot file readable without the PIN after reboot\n");
        finish(1);
    }
    say("PROBE: LOCKED after reboot (expected)\n");

    if (run_nilkeyd_defaults("fscrypt", "1234", NULL) != 0) {
        say("PROBE: FAIL default-path unlock after reboot (device secret lost?)\n");
        finish(1);
    }
    f = open("/data/user/reboot.txt", O_RDONLY);
    if (f < 0) {
        say("PROBE: FAIL reboot file still unreadable after the correct PIN: %s\n",
            strerror(errno));
        finish(1);
    }
    char buf[32] = {0};
    ssize_t n = read(f, buf, sizeof(buf) - 1);
    close(f);
    if (n != 13 || memcmp(buf, "reboot-secret", 13) != 0) {
        say("PROBE: FAIL wrong plaintext after reboot unlock\n");
        finish(1);
    }

    // The production lock path: no PIN, default user-data target list. Then the
    // same PIN must re-derive the key and read the file again.
    if (run_nilkeyd_defaults_lock() != 0) {
        say("PROBE: FAIL default-path lock after reboot\n");
        finish(1);
    }
    f = open("/data/user/reboot.txt", O_RDONLY);
    if (f >= 0) {
        say("PROBE: FAIL reboot file readable after default-path lock\n");
        finish(1);
    }
    say("PROBE: LOCKED (key evicted) after default-path lock\n");
    if (run_nilkeyd_defaults("fscrypt", "1234", NULL) != 0) {
        say("PROBE: FAIL unlock after default-path lock\n");
        finish(1);
    }
    f = open("/data/user/reboot.txt", O_RDONLY);
    if (f < 0) {
        say("PROBE: FAIL reboot file unreadable after re-unlock: %s\n", strerror(errno));
        finish(1);
    }
    memset(buf, 0, sizeof(buf));
    n = read(f, buf, sizeof(buf) - 1);
    close(f);
    if (n != 13 || memcmp(buf, "reboot-secret", 13) != 0) {
        say("PROBE: FAIL wrong plaintext after re-unlock\n");
        finish(1);
    }
    say("PROBE: READY fscrypt reboot-verify phase (PIN + persistent secret, lock + unlock)\n");
    finish(0);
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
    if (mkdir("/data/user", 0700) < 0 && errno != EEXIST) {
        say("PROBE: FAIL mkdir /data/user: %s\n", strerror(errno));
        finish(1);
    }
    int dirfd = open("/data/user", O_RDONLY | O_DIRECTORY);
    if (dirfd < 0) {
        say("PROBE: FAIL open /data/user: %s\n", strerror(errno));
        finish(1);
    }

    // Kernel preflight: distinguish "fscrypt unsupported" (skip) from a
    // nilkeyd/ioctl bug (fail) before blaming the daemon.
    if (add_probe_key(dirfd) < 0) {
        int e = errno;
        if (e == EOPNOTSUPP || e == ENOTTY || e == ENODEV) {
            say("PROBE: SKIP fscrypt unsupported by this kernel/filesystem (%s)\n",
                strerror(e));
            finish(77);
        }
        say("PROBE: FAIL ADD_KEY preflight: %s\n", strerror(e));
        finish(1);
    }
    close(dirfd);
    say("PROBE: kernel fscrypt ADD_KEY OK\n");

    int phase = phase_mode();
    if (phase == 1) reboot_write_phase();
    if (phase == 2) reboot_verify_phase();

    if (run_nilkeyd("init", "1234", NULL) != 0) {
        say("PROBE: FAIL nilkeyd init\n");
        finish(1);
    }
    if (run_nilkeyd("fscrypt", "1234", "/data/user") != 0) {
        say("PROBE: FAIL nilkeyd fscrypt (first apply)\n");
        finish(1);
    }

    // A second, independent record (different device secret -> different
    // master key) must be refused: the directory already uses key A, and
    // reporting success for key B would be a lie.
    if (run_nilkeyd_at("init", "5678", NULL, "/rec2.json", "/sec2.key") != 0) {
        say("PROBE: FAIL second key record init\n");
        finish(1);
    }
    if (run_nilkeyd_at("fscrypt", "5678", "/data/user", "/rec2.json", "/sec2.key") == 0) {
        say("PROBE: FAIL a different key was reported as applied\n");
        finish(1);
    }
    say("PROBE: different key refused (no false success)\n");

    int f = open("/data/user/probe.txt", O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (f < 0) {
        say("PROBE: FAIL create encrypted file: %s\n", strerror(errno));
        finish(1);
    }
    if (write(f, "secret", 6) != 6) {
        say("PROBE: FAIL write encrypted file\n");
        finish(1);
    }
    close(f);
    sync();

    // Lock: drop the filesystem's keyring by unmounting and remounting.
    if (umount("/data") < 0) {
        say("PROBE: FAIL umount: %s\n", strerror(errno));
        finish(1);
    }
    if (mount("/dev/vda", "/data", "ext4", 0, "") < 0) {
        say("PROBE: FAIL remount: %s\n", strerror(errno));
        finish(1);
    }

    f = open("/data/user/probe.txt", O_RDONLY);
    if (f >= 0) {
        say("PROBE: FAIL file readable without the unlock key\n");
        finish(1);
    }
    say("PROBE: LOCKED without key (expected)\n");

    // A wrong PIN must fail before any key is installed and leave data locked.
    if (run_nilkeyd("fscrypt", "9999", "/data/user") == 0) {
        say("PROBE: FAIL nilkeyd accepted a wrong PIN\n");
        finish(1);
    }
    f = open("/data/user/probe.txt", O_RDONLY);
    if (f >= 0) {
        say("PROBE: FAIL wrong PIN still unlocked the data\n");
        finish(1);
    }
    say("PROBE: wrong PIN refused, data still locked\n");

    if (run_nilkeyd("fscrypt", "1234", "/data/user") != 0) {
        say("PROBE: FAIL nilkeyd fscrypt (unlock)\n");
        finish(1);
    }
    f = open("/data/user/probe.txt", O_RDONLY);
    if (f < 0) {
        say("PROBE: FAIL file unreadable after correct PIN: %s\n", strerror(errno));
        finish(1);
    }
    char buf[16] = {0};
    ssize_t n = read(f, buf, sizeof(buf) - 1);
    close(f);
    if (n != 6 || memcmp(buf, "secret", 6) != 0) {
        say("PROBE: FAIL unexpected plaintext after unlock\n");
        finish(1);
    }
    say("PROBE: UNLOCKED and read the encrypted file\n");

    // ── Explicit lock while a file is still open: must NOT claim locked ──────
    int held = open("/data/user/probe.txt", O_RDONLY | O_CLOEXEC);
    if (held < 0) {
        say("PROBE: FAIL reopen for busy lock test: %s\n", strerror(errno));
        finish(1);
    }
    if (run_nilkeyd_lock("/data/user") == 0) {
        say("PROBE: FAIL lock claimed success while a file was still open\n");
        finish(1);
    }
    // The kernel kept the key because the file is open, so the data must still
    // be readable through that handle (and the tool must say so).
    char heldbuf[8] = {0};
    if (pread(held, heldbuf, 6, 0) != 6 || memcmp(heldbuf, "secret", 6) != 0) {
        say("PROBE: FAIL data was already unreadable during the busy lock\n");
        finish(1);
    }
    say("PROBE: lock while a file is open reports the key is still resident\n");
    close(held);

    // ── Explicit lock with nothing open: the key must be evicted ─────────────
    if (run_nilkeyd_lock("/data/user") != 0) {
        say("PROBE: FAIL nilkeyd fscrypt lock did not evict the key\n");
        finish(1);
    }
    f = open("/data/user/probe.txt", O_RDONLY);
    int lock_errno = errno;
    if (f >= 0) {
        say("PROBE: FAIL file still readable after lock\n");
        finish(1);
    }
    // Without the key the kernel cannot even decode the encrypted filename, so
    // the lookup fails; on ext4 that is ENOENT (the directory reads as empty),
    // while some filesystems/kernels report ENOKEY or EACCES. Any of the three
    // proves the data is unreadable; an actual open() success does not.
    if (lock_errno != ENOENT && lock_errno != ENOKEY && lock_errno != EACCES) {
        say("PROBE: FAIL unexpected errno after lock: %s (want ENOENT/ENOKEY/EACCES)\n",
            strerror(lock_errno));
        finish(1);
    }
    say("PROBE: LOCKED (key evicted); read denied (%s)\n", strerror(lock_errno));

    // Locking again is idempotent: success with no change, not an error.
    if (run_nilkeyd_lock("/data/user") != 0) {
        say("PROBE: FAIL locking an already-locked directory was an error\n");
        finish(1);
    }
    say("PROBE: lock is idempotent (already locked, no change)\n");

    // A wrong PIN after eviction is still refused (no key re-added).
    if (run_nilkeyd("fscrypt", "9999", "/data/user") == 0) {
        say("PROBE: FAIL nilkeyd accepted a wrong PIN after eviction\n");
        finish(1);
    }
    say("PROBE: wrong PIN refused after eviction\n");

    // The correct PIN must re-derive the key from the PIN + persistent device
    // secret and make the file readable again.
    if (run_nilkeyd("fscrypt", "1234", "/data/user") != 0) {
        say("PROBE: FAIL nilkeyd fscrypt could not unlock after eviction\n");
        finish(1);
    }
    f = open("/data/user/probe.txt", O_RDONLY);
    if (f < 0) {
        say("PROBE: FAIL file unreadable after re-unlock: %s\n", strerror(errno));
        finish(1);
    }
    memset(buf, 0, sizeof(buf));
    n = read(f, buf, sizeof(buf) - 1);
    close(f);
    if (n != 6 || memcmp(buf, "secret", 6) != 0) {
        say("PROBE: FAIL unexpected plaintext after eviction unlock\n");
        finish(1);
    }
    say("PROBE: UNLOCKED after eviction and read the file\n");

    // Idempotent re-apply while already unlocked (GET_POLICY + same key).
    if (run_nilkeyd("fscrypt", "1234", "/data/user") != 0) {
        say("PROBE: FAIL second apply while unlocked was not idempotent\n");
        finish(1);
    }
    // ── Legacy v1 policy directory: nilkeyd lock must evict it too ──────────
    // A v1 directory names its key by an 8-byte descriptor, not a v2
    // identifier. Locking must extract that descriptor (offset 4) and
    // remove the key by descriptor spec -- refusing v1 would leave the
    // data unlocked while reporting "locked" elsewhere.
    {
        static const unsigned char desc[8] = {'v', '1', 'p', 'r', 'o', 'b', 'e', '!'};
        if (mkdir("/data/v1legacy", 0700) < 0 && errno != EEXIST) {
            say("PROBE: FAIL mkdir /data/v1legacy: %s\n", strerror(errno));
            finish(1);
        }
        int vfd = open("/data/v1legacy", O_RDONLY | O_DIRECTORY);
        if (vfd < 0) {
            say("PROBE: FAIL open /data/v1legacy: %s\n", strerror(errno));
            finish(1);
        }
        if (add_descriptor_key(vfd, desc) < 0) {
            say("PROBE: FAIL ADD_KEY by descriptor: %s\n", strerror(errno));
            finish(1);
        }
        if (set_v1_policy(vfd, desc) < 0) {
            say("PROBE: FAIL SET_ENCRYPTION_POLICY v1: %s\n", strerror(errno));
            finish(1);
        }
        close(vfd);
        int vf = open("/data/v1legacy/probe.txt", O_WRONLY | O_CREAT | O_TRUNC, 0600);
        if (vf < 0) {
            say("PROBE: FAIL create v1 encrypted file: %s\n", strerror(errno));
            finish(1);
        }
        if (write(vf, "v1-secret", 9) != 9) {
            say("PROBE: FAIL write v1 encrypted file\n");
            finish(1);
        }
        close(vf);
        sync();

        if (run_nilkeyd_lock("/data/v1legacy") != 0) {
            say("PROBE: FAIL nilkeyd lock did not evict the v1 key\n");
            finish(1);
        }
        int rf = open("/data/v1legacy/probe.txt", O_RDONLY);
        int rerr = errno;
        if (rf >= 0) {
            say("PROBE: FAIL v1 file still readable after lock\n");
            finish(1);
        }
        if (rerr != ENOENT && rerr != ENOKEY && rerr != EACCES) {
            say("PROBE: FAIL unexpected errno after v1 lock: %s (want ENOENT/ENOKEY/EACCES)\n",
                strerror(rerr));
            finish(1);
        }
        say("PROBE: V1 LOCKED (descriptor key evicted); read denied (%s)\n",
            strerror(rerr));

        // Locking a v1 directory again is idempotent, like v2.
        if (run_nilkeyd_lock("/data/v1legacy") != 0) {
            say("PROBE: FAIL locking an already-locked v1 directory was an error\n");
            finish(1);
        }
        say("PROBE: v1 lock is idempotent\n");

        // Eviction is not deletion: re-adding the descriptor key must make
        // the file readable with its original contents.
        vfd = open("/data/v1legacy", O_RDONLY | O_DIRECTORY);
        if (vfd < 0 || add_descriptor_key(vfd, desc) < 0) {
            say("PROBE: FAIL re-add v1 descriptor key: %s\n", strerror(errno));
            finish(1);
        }
        close(vfd);
        rf = open("/data/v1legacy/probe.txt", O_RDONLY);
        if (rf < 0) {
            say("PROBE: FAIL v1 file unreadable after descriptor re-add: %s\n",
                strerror(errno));
            finish(1);
        }
        char vbuf[16] = {0};
        ssize_t vn = read(rf, vbuf, sizeof(vbuf) - 1);
        close(rf);
        if (vn != 9 || memcmp(vbuf, "v1-secret", 9) != 0) {
            say("PROBE: FAIL unexpected plaintext in v1 file after re-add\n");
            finish(1);
        }
        say("PROBE: V1 READABLE after descriptor re-add (data intact)\n");
    }

    say("PROBE: READY fscrypt v2 eviction/idempotence/unlock + v1 eviction verified\n");
    finish(0);
    return 0;
}
