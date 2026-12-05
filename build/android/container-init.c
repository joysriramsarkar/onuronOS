// build/android/container-init.c — stub "Android init" for the container proof.
//
// ADR-0017 step 2 wants a real container launch, not a mock. This program is the
// guest's PID 1: nilandroidd's spawn path unshares the namespaces, pivots into
// the stub rootfs, applies the mount plan and execs this file. Everything it
// prints is observed from inside the container; the harness checks it.
//
// It is deliberately *not* Android: no zygote, no Binder service manager, no
// SurfaceFlinger. It proves the isolation plumbing only.
//
// Build: gcc -static -O2 -Wall -o init container-init.c

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int read_trimmed(const char *path, char *out, size_t size) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return -1;
    }
    ssize_t n = read(fd, out, size - 1);
    close(fd);
    if (n < 0) {
        return -1;
    }
    out[n] = '\0';
    while (n > 0 && (out[n - 1] == '\n' || out[n - 1] == '\r')) {
        out[--n] = '\0';
    }
    return 0;
}

int main(void) {
    printf("CONTAINER: pid=%d\n", (int)getpid());

    char marker[256];
    if (read_trimmed("/rootfs-marker", marker, sizeof(marker)) == 0) {
        printf("CONTAINER: rootfs_marker=%s\n", marker);
    } else {
        printf("CONTAINER: rootfs_marker=FAIL:%s\n", strerror(errno));
    }

    if (read_trimmed("/system/marker", marker, sizeof(marker)) == 0) {
        printf("CONTAINER: system_marker=%s\n", marker);
    } else {
        printf("CONTAINER: system_marker=FAIL:%s\n", strerror(errno));
    }

    // /data is a read-write bind mount of the container's own storage: the
    // seeded host file must be visible and a new file must reach the host.
    int data_read = read_trimmed("/data/host-marker", marker, sizeof(marker));
    int data_write = -1;
    if (data_read == 0) {
        int fd = open("/data/from-container", O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
        if (fd >= 0) {
            const char *line = "written-by-container-init\n";
            data_write = (write(fd, line, strlen(line)) == (ssize_t)strlen(line)) ? 0 : -1;
            close(fd);
        }
    }
    printf(
        "CONTAINER: data=%s\n",
        (data_read == 0 && data_write == 0) ? "ok" : "FAIL"
    );

    // Advisory: /system is bind-mounted read-only. Some kernels refuse the
    // remount inside a user namespace; report what actually happened.
    int ro_probe = open("/system/should-not-be-writable", O_WRONLY | O_CREAT | O_CLOEXEC, 0644);
    if (ro_probe >= 0) {
        close(ro_probe);
        printf("CONTAINER: system_readonly=NO\n");
    } else if (errno == EROFS || errno == EACCES) {
        printf("CONTAINER: system_readonly=OK\n");
    } else {
        printf("CONTAINER: system_readonly=UNKNOWN:%s\n", strerror(errno));
    }

    printf("CONTAINER: done\n");
    fflush(stdout);
    return 0;
}
