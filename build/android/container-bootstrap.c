// build/android/container-bootstrap.c — put the stub container rootfs on its own
// mount, then hand over to nilandroidd.
//
// Why this exists: the initial root filesystem of a kernel booted from an
// initramfs is `rootfs` (ramfs) and the kernel marks that mount MNT_LOCKED. A
// bind mount of any subdirectory inherits the flag, and pivot_root() refuses a
// locked new root with EINVAL. On a real device the container rootfs lives on
// the /data filesystem, so this only affects an all-initramfs test image — but
// the test must not pretend: it mounts a dedicated tmpfs for the container
// storage (what /data would be) and copies the baked layout into it.
//
// It is test scaffolding, not product code. Build: gcc -static -O2.

#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#define SRC "/android-src"
#define DST "/run/android"
#define NILANDROIDD "/usr/bin/nilandroidd"

static int copy_file(const char *src, const char *dst, mode_t mode) {
    int in = open(src, O_RDONLY | O_CLOEXEC);
    if (in < 0) {
        fprintf(stderr, "bootstrap: open %s: %s\n", src, strerror(errno));
        return -1;
    }
    int out = open(dst, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, mode & 0777);
    if (out < 0) {
        fprintf(stderr, "bootstrap: create %s: %s\n", dst, strerror(errno));
        close(in);
        return -1;
    }
    char buffer[65536];
    ssize_t n;
    int result = 0;
    while ((n = read(in, buffer, sizeof(buffer))) > 0) {
        ssize_t written = 0;
        while (written < n) {
            ssize_t chunk = write(out, buffer + written, (size_t)(n - written));
            if (chunk <= 0) {
                fprintf(stderr, "bootstrap: write %s: %s\n", dst, strerror(errno));
                result = -1;
                break;
            }
            written += chunk;
        }
        if (result != 0) {
            break;
        }
    }
    if (n < 0) {
        fprintf(stderr, "bootstrap: read %s: %s\n", src, strerror(errno));
        result = -1;
    }
    fchmod(out, mode & 0777);
    close(in);
    close(out);
    return result;
}

static int copy_tree(const char *src, const char *dst) {
    struct stat st;
    if (lstat(src, &st) != 0) {
        fprintf(stderr, "bootstrap: stat %s: %s\n", src, strerror(errno));
        return -1;
    }
    if (S_ISDIR(st.st_mode)) {
        if (mkdir(dst, (st.st_mode & 0777) | 0700) != 0 && errno != EEXIST) {
            fprintf(stderr, "bootstrap: mkdir %s: %s\n", dst, strerror(errno));
            return -1;
        }
        DIR *dir = opendir(src);
        if (!dir) {
            fprintf(stderr, "bootstrap: opendir %s: %s\n", src, strerror(errno));
            return -1;
        }
        int result = 0;
        struct dirent *entry;
        while ((entry = readdir(dir)) != NULL) {
            if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) {
                continue;
            }
            char child_src[1024];
            char child_dst[1024];
            snprintf(child_src, sizeof(child_src), "%s/%s", src, entry->d_name);
            snprintf(child_dst, sizeof(child_dst), "%s/%s", dst, entry->d_name);
            if (copy_tree(child_src, child_dst) != 0) {
                result = -1;
                break;
            }
        }
        closedir(dir);
        return result;
    }
    if (S_ISREG(st.st_mode)) {
        return copy_file(src, dst, st.st_mode);
    }
    if (S_ISLNK(st.st_mode)) {
        char target[1024];
        ssize_t n = readlink(src, target, sizeof(target) - 1);
        if (n < 0) {
            fprintf(stderr, "bootstrap: readlink %s: %s\n", src, strerror(errno));
            return -1;
        }
        target[n] = '\0';
        unlink(dst);
        if (symlink(target, dst) != 0) {
            fprintf(stderr, "bootstrap: symlink %s -> %s: %s\n", dst, target, strerror(errno));
            return -1;
        }
        return 0;
    }
    return 0;
}

int main(int argc, char **argv) {
    // The pinned Alpine virt kernel has no user namespaces, so a bring-up image
    // can ask nilandroidd for its explicitly-degraded mode. Only an argv flag
    // (set by the harness's service line) enables it; nothing else does.
    // --tmpfs-mb=N sizes the staging tmpfs (default 64m, the stub layout);
    // a real Android rootfs needs more. Test scaffolding only.
    const char *tmpfs_size = "size=64m";
    char size_buf[64];
    int no_copy = 0;
    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--allow-no-userns") == 0) {
            setenv("ONURON_ANDROID_ALLOW_NO_USERNS", "1", 1);
        } else if (strcmp(argv[i], "--allow-kmsg") == 0) {
            setenv("ONURON_ANDROID_ALLOW_KMSG", "1", 1);
        } else if (strcmp(argv[i], "--display-bridge") == 0) {
            // Spawn the host Wayland compositor for Waydroid's
            // hwcomposer (run 7 blocker). Opt-in flag only, same as
            // the other bring-up gates above.
            setenv("ONURON_ANDROID_DISPLAY_BRIDGE", "1", 1);
        } else if (strcmp(argv[i], "--no-copy") == 0) {
            // Skip the tmpfs staging copy: hand nilandroidd the baked
            // layout in place. nilandroidd's enter_container_root has
            // an anchor-bind retry for the locked initramfs root, so
            // the copy is only needed when that path is unavailable.
            // (A multi-GB copy under emulation takes longer than the
            // boot it enables.)
            no_copy = 1;
        } else if (strncmp(argv[i], "--tmpfs-mb=", 11) == 0) {
            snprintf(size_buf, sizeof(size_buf), "size=%sm", argv[i] + 11);
            tmpfs_size = size_buf;
        }
    }

    const char *base = DST;
    if (no_copy) {
        fprintf(stderr, "bootstrap: --no-copy, launching from %s in place\n", SRC);
        base = SRC;
    } else {
        mkdir("/run", 0755);
        mkdir(DST, 0755);
        if (mount("tmpfs", DST, "tmpfs", 0, tmpfs_size) != 0) {
            fprintf(stderr, "bootstrap: mount tmpfs at %s: %s\n", DST, strerror(errno));
            return 1;
        }
        fprintf(stderr, "bootstrap: copying %s -> %s\n", SRC, DST);
        if (copy_tree(SRC, DST) != 0) {
            fprintf(stderr, "bootstrap: copying the stub layout failed\n");
            return 1;
        }
        fprintf(stderr, "bootstrap: layout copied\n");
    }
    char *child_argv[] = {(char *)NILANDROIDD, "--launch-once", (char *)base, NULL};
    execv(NILANDROIDD, child_argv);
    fprintf(stderr, "bootstrap: exec %s: %s\n", NILANDROIDD, strerror(errno));
    return 1;
}

