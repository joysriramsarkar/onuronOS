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
#include <stdlib.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static void probe(const char *path) {
    struct stat st;
    if (stat(path, &st) == 0) {
        printf("PROBE %s exists mode=%o uid=%d size=%lld\n", path, st.st_mode & 0777, (int)st.st_uid, (long long)st.st_size);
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
    probe("/dev/zero");
    probe("/dev/full");
    probe("/dev/random");
    probe("/dev/urandom");
    probe("/dev/ptmx");
    probe("/dev/binder");
    probe("/dev/hwbinder");
    probe("/run/binderfs/binder");
    probe("/dev/dri");
    probe("/dev/dri/renderD128");
    probe("/run/user");
    probe("/run/user/1000");
    probe("/run/user/1000/wayland-0");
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

    // Mountinfo: the anchor-pivot path leaks "/run/onuron-root-anchor"
    // into fd paths (ART's trace_marker allowlist rejects it). Dump
    // the mount tree shape to see which mounts carry the prefix.
    {
        int mfd = open("/proc/self/mountinfo", O_RDONLY);
        if (mfd >= 0) {
            static char mbuf[262144];
            size_t mlen = 0;
            ssize_t mn;
            while (mlen < sizeof(mbuf) - 1 &&
                   (mn = read(mfd, mbuf + mlen, sizeof(mbuf) - 1 - mlen)) > 0)
                mlen += (size_t)mn;
            mbuf[mlen] = 0;
            int shown = 0;
            char *p = mbuf;
            while (*p && shown < 60) {
                char *eol = strchr(p, '\n');
                if (!eol) break;
                *eol = 0;
                if (strstr(p, "sysfs") || strstr(p, "onuron-root-anchor") ||
                    strstr(p, "tracefs") || strstr(p, " /proc ") ||
                    strstr(p, " /apex") || strstr(p, " /system") ||
                    strstr(p, " / ") || strstr(p, " 109 "))
                    printf("MOUNTINFO %s\n", p);
                shown++;
                p = eol + 1;
            }
            printf("MOUNTINFO_TOTAL_BYTES %zu shown_cap=%d\n", mlen, shown);
            close(mfd);
        }
        fflush(stdout);
    }

    // fd-path probe: ART allowlist compares readlink(/proc/self/fd/N).
    // Also mount tracefs the way init will, open trace_marker, and
    // check its fd path — separates "our ns tree is tainted" from
    // "zygote's namespace/root differs".
    {
        if (mount("tracefs", "/sys/kernel/tracing", "tracefs", 0, NULL) == 0) {
            int tfd = open("/sys/kernel/tracing/trace_marker", O_WRONLY);
            if (tfd >= 0) {
                char linkbuf[512];
                char fdp[64];
                snprintf(fdp, sizeof(fdp), "/proc/self/fd/%d", tfd);
                ssize_t ln = readlink(fdp, linkbuf, sizeof(linkbuf) - 1);
                if (ln > 0) {
                    linkbuf[ln] = 0;
                    printf("FDPATH trace_marker=%s\n", linkbuf);
                }
                close(tfd);
            } else {
                printf("FDPATH trace_marker_open failed errno=%d\n", errno);
            }
            umount("/sys/kernel/tracing");
        } else {
            printf("FDPATH tracefs_mount failed errno=%d\n", errno);
        }
        fflush(stdout);
    }
    {
        int sfd = open("/sys/kernel/uevent_seqnum", O_RDONLY);
        if (sfd >= 0) {
            char linkbuf[512];
            char fdp[64];
            snprintf(fdp, sizeof(fdp), "/proc/self/fd/%d", sfd);
            ssize_t ln = readlink(fdp, linkbuf, sizeof(linkbuf) - 1);
            if (ln > 0) {
                linkbuf[ln] = 0;
                printf("FDPATH sysfs_fd=%s\n", linkbuf);
            }
            close(sfd);
        } else {
            printf("FDPATH sysfs_open failed errno=%d\n", errno);
        }
        fflush(stdout);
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

    // Watcher: find zygote64 when it appears and dump its mount
    // namespace view (ART's trace_marker allowlist sees an anchored
    // path in zygote but not in this process — capture why).
    {
        pid_t wpid = fork();
        if (wpid == 0) {
            for (int iter = 0; iter < 900; iter++) {
                DIR *pd = opendir("/proc");
                if (!pd) break;
                struct dirent *e;
                int found_pid = -1;
                while ((e = readdir(pd)) != NULL) {
                    if (e->d_name[0] < '0' || e->d_name[0] > '9') continue;
                    char cbuf[256];
                    char cpath[300];
                    snprintf(cpath, sizeof(cpath), "/proc/%s/cmdline", e->d_name);
                    int cfd = open(cpath, O_RDONLY);
                    if (cfd < 0) continue;
                    ssize_t cn = read(cfd, cbuf, sizeof(cbuf) - 1);
                    close(cfd);
                    if (cn > 0) {
                        cbuf[cn] = 0;
                        if (strstr(cbuf, "zygote64") || strstr(cbuf, "app_process")) {
                            found_pid = atoi(e->d_name);
                            break;
                        }
                    }
                }
                closedir(pd);
                if (found_pid > 0) {
                    char linkbuf[512];
                    char lpath[300];
                    snprintf(lpath, sizeof(lpath), "/proc/%d/root", found_pid);
                    ssize_t ln = readlink(lpath, linkbuf, sizeof(linkbuf) - 1);
                    if (ln > 0) { linkbuf[ln] = 0; printf("ZYGOTE %d root=%s\n", found_pid, linkbuf); }
                    snprintf(lpath, sizeof(lpath), "/proc/%d/cwd", found_pid);
                    ln = readlink(lpath, linkbuf, sizeof(linkbuf) - 1);
                    if (ln > 0) { linkbuf[ln] = 0; printf("ZYGOTE %d cwd=%s\n", found_pid, linkbuf); }
                    {
                        struct stat zroot, sroot, up1, up2;
                        char zp[300];
                        snprintf(zp, sizeof(zp), "/proc/%d/root", found_pid);
                        int zr = stat(zp, &zroot);
                        int sr2 = stat("/proc/self/root", &sroot);
                        int u1 = stat("/proc/self/root/..", &up1);
                        int u2 = stat("/proc/self/root/../..", &up2);
                        printf("ZYROOT stat_r=%d dev=%lu ino=%llu | self_r=%d dev=%lu ino=%llu | up1_r=%d ino=%llu | up2_r=%d dev=%lu ino=%llu\n",
                               zr, (unsigned long)zroot.st_dev, (unsigned long long)zroot.st_ino,
                               sr2, (unsigned long)sroot.st_dev, (unsigned long long)sroot.st_ino,
                               u1, (unsigned long long)up1.st_ino,
                               u2, (unsigned long)up2.st_dev, (unsigned long long)up2.st_ino);
                        fflush(stdout);
                    }
                    snprintf(lpath, sizeof(lpath), "/proc/%d/ns/mnt", found_pid);
                    ln = readlink(lpath, linkbuf, sizeof(linkbuf) - 1);
                    if (ln > 0) { linkbuf[ln] = 0; printf("ZYGOTE %d mnt=%s\n", found_pid, linkbuf); }
                    // fd links + maps head for the anchored-path mystery.
                    // Poll: ART opens trace_marker only near
                    // forkSystemServer, ~30s after zygote starts.
                    {
                        for (int poll = 0; poll < 300; poll++) {
                            char fdpath[300];
                            snprintf(fdpath, sizeof(fdpath), "/proc/%d/fd", found_pid);
                            DIR *fdd = opendir(fdpath);
                            int seen_trace = 0;
                            if (fdd) {
                                struct dirent *fe;
                                while ((fe = readdir(fdd)) != NULL) {
                                    if (fe->d_name[0] < '0' || fe->d_name[0] > '9') continue;
                                    char fl[300], fb[512];
                                    snprintf(fl, sizeof(fl), "/proc/%d/fd/%s", found_pid, fe->d_name);
                                    ssize_t ll = readlink(fl, fb, sizeof(fb) - 1);
                                    if (ll > 0) {
                                        fb[ll] = 0;
                                        if (strstr(fb, "trace_marker")) {
                                            printf("ZYFD %d fd=%s -> %s\n", found_pid, fe->d_name, fb);
                                            seen_trace = 1;
                                        }
                                    }
                                }
                                closedir(fdd);
                            }
                            if (seen_trace) break;
                            usleep(200000);
                        }
                        fflush(stdout);
                        snprintf(lpath, sizeof(lpath), "/proc/%d/maps", found_pid);
                        int mapfd = open(lpath, O_RDONLY);
                        if (mapfd >= 0) {
                            char mbuf2[4096];
                            ssize_t mn2 = read(mapfd, mbuf2, sizeof(mbuf2) - 1);
                            if (mn2 > 0) {
                                mbuf2[mn2] = 0;
                                // print first line containing libart or /apex
                                char *mp = mbuf2;
                                while (mp && *mp) {
                                    char *eol = strchr(mp, '\n');
                                    if (!eol) break;
                                    *eol = 0;
                                    if (strstr(mp, "libart.so") || strstr(mp, "zygote")) {
                                        printf("ZYMAP %s\n", mp);
                                        break;
                                    }
                                    mp = eol + 1;
                                }
                            }
                            close(mapfd);
                        }
                        fflush(stdout);
                    }
                    snprintf(lpath, sizeof(lpath), "/proc/%d/mountinfo", found_pid);
                    int mfd2 = open(lpath, O_RDONLY);
                    if (mfd2 >= 0) {
                        static char b2[262144];
                        size_t ml2 = 0;
                        ssize_t r2;
                        while (ml2 < sizeof(b2) - 1 && (r2 = read(mfd2, b2 + ml2, sizeof(b2) - 1 - ml2)) > 0)
                            ml2 += (size_t)r2;
                        b2[ml2] = 0;
                        char *p = b2;
                        while (*p) {
                            char *eol = strchr(p, '\n');
                            if (!eol) break;
                            *eol = 0;
                            printf("ZYMOUNT %s\n", p);
                            p = eol + 1;
                        }
                        close(mfd2);
                    }
                    fflush(stdout);
                    break;
                }
                usleep(200000);
            }
            _exit(0);
        }
        printf("LAUNCHER zygote watcher forked pid=%d\n", wpid);
        fflush(stdout);
    }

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
