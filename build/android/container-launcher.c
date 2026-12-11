// build/android/container-launcher.c — diagnostic container PID 1 front-end.
//
// Test scaffolding: baked as the container rootfs /init by
// container-android-boot-test.py --diagnostic-launcher. Prints the
// environment nilandroidd set up (probes, /dev listing, cmdline),
// then execs the real Android init so its logs follow on the same
// serial stream. NOT product code.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <signal.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static void probe(const char *path) {
    struct stat st;
    if (stat(path, &st) == 0) {
        printf("PROBE %s exists mode=%o size=%lld\n", path, st.st_mode & 0777, (long long)st.st_size);
    } else {
        printf("PROBE %s MISSING errno=%d (%s)\n", path, errno, strerror(errno));
    }
    fflush(stdout);
}

int main(void) {
    printf("LAUNCHER pid=%d uid=%d\n", getpid(), getuid());
    probe("/proc/cmdline");
    probe("/system/bin/init");
    probe("/vendor/etc/selinux/plat_sepolicy_vers.txt");
    probe("/dev/kmsg");
    probe("/dev/null");
    probe("/dev/binder");
    probe("/dev/hwbinder");
    probe("/run/binderfs/binder");
    probe("/debug_ramdisk");
    probe("/second_stage_resources");

    // NOTE: /dev/kmsg write ratelimiting is per-opener in the kernel
    // (not the printk_ratelimit sysctl); the harness disables it via
    // the printk.devkmsg=on kernel cmdline param instead.

    char buf[1024];
    int fd = open("/proc/cmdline", O_RDONLY);
    if (fd >= 0) {
        ssize_t n = read(fd, buf, sizeof(buf) - 1);
        if (n > 0) {
            buf[n] = '\0';
            printf("LAUNCHER cmdline: %s\n", buf);
        }
        close(fd);
    }

    DIR *d = opendir("/dev");
    if (d) {
        printf("LAUNCHER /dev:");
        struct dirent *e;
        while ((e = readdir(d)) != NULL) {
            printf(" %s", e->d_name);
        }
        printf("\n");
        closedir(d);
    }
    fflush(stdout);

    // Diagnostic: fork a logcat reader that waits for logd's socket
    // (apex linker only resolves after init mounts apexes, so a
    // pre-init standalone servicemanager probe cannot exec), then
    // streams the log buffer to the serial console. This surfaces
    // service death reasons (e.g. servicemanager) that otherwise
    // live only in logd's in-memory buffer.
    {
        pid_t rd = fork();
        if (rd == 0) {
            struct stat st;
            for (int i = 0; i < 600; i++) {
                if (stat("/dev/socket/logd", &st) == 0) {
                    break;
                }
                sleep(1);
            }
            char *lc_argv[] = {"/system/bin/logcat", "-v", "brief", "*:V", NULL};
            execve("/system/bin/logcat", lc_argv, environ);
            printf("LAUNCHER logcat execve FAILED errno=%d (%s)\n", errno, strerror(errno));
            fflush(stdout);
            _exit(127);
        }
        printf("LAUNCHER logcat reader forked pid=%d\n", rd);
        fflush(stdout);
    }

    char *argv[] = {"/system/bin/init", NULL};
    extern char **environ;
    execve("/system/bin/init", argv, environ);
    printf("LAUNCHER execve FAILED errno=%d (%s)\n", errno, strerror(errno));
    fflush(stdout);
    return 127;
}
