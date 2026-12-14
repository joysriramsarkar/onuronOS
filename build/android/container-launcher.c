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

extern char **environ;

static void probe(const char *path) {
    struct stat st;
    if (stat(path, &st) == 0) {
        printf("PROBE %s exists mode=%o uid=%d size=%lld\n", path, st.st_mode & 0777, (int)st.st_uid, (long long)st.st_size);
    } else {
        printf("PROBE %s MISSING errno=%d (%s)\n", path, errno, strerror(errno));
    }
    fflush(stdout);
}

// Run debuggerd -b against a pid with a hard timeout (20s): native
// backtraces for every thread. Output inherits stdout (the serial
// console). A wedged target must not wedge the dumper loop.
static int run_debuggerd(int pid, const char *label) {
    printf("SFDEBUG %s pid=%d via debuggerd\n", label, pid);
    fflush(stdout);
    pid_t c = fork();
    if (c == 0) {
        char pidbuf[32];
        snprintf(pidbuf, sizeof(pidbuf), "%d", pid);
        char *argv[] = {"/system/bin/debuggerd", "-b", pidbuf, NULL};
        execve("/system/bin/debuggerd", argv, environ);
        fprintf(stderr, "SFDEBUG exec debuggerd failed errno=%d\n", errno);
        _exit(127);
    }
    if (c < 0) return -1;
    for (int i = 0; i < 200; i++) {
        int st;
        pid_t w = waitpid(c, &st, WNOHANG);
        if (w == c) return WIFEXITED(st) ? WEXITSTATUS(st) : 128;
        usleep(100000);
    }
    kill(c, SIGKILL);
    waitpid(c, NULL, 0);
    printf("SFDEBUG %s pid=%d debuggerd timed out (killed)\n", label, pid);
    fflush(stdout);
    return -1;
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

    // Diagnostic: ask system_server for an ART thread dump every ~60s
    // once it appears. The watchdog only prints the blocked main
    // thread's annotated stack; the thread HOLDING DMS's mSyncRoot
    // is invisible in logcat otherwise. SIGQUIT makes ART dump all
    // Java threads (including "DisplayManager") with their held
    // locks, which is what pins the current boot wall down.
    {
        pid_t dpid = fork();
        if (dpid == 0) {
            int dumps_done = 0;
            for (int round = 0; round < 12; round++) {
                pid_t ss = -1;
                DIR *pd = opendir("/proc");
                if (pd) {
                    struct dirent *e;
                    while ((e = readdir(pd)) != NULL) {
                        if (e->d_name[0] < '0' || e->d_name[0] > '9') continue;
                        char cp[300], cb[256];
                        snprintf(cp, sizeof(cp), "/proc/%s/cmdline", e->d_name);
                        int fd = open(cp, O_RDONLY);
                        if (fd < 0) continue;
                        ssize_t n = read(fd, cb, sizeof(cb) - 1);
                        close(fd);
                        if (n > 0) {
                            cb[n] = 0;
                            if (strstr(cb, "system_server")) {
                                ss = atoi(e->d_name);
                                break;
                            }
                        }
                    }
                    closedir(pd);
                }
                // SurfaceFlinger thread wchans: DMS's
                // getBootDisplayModeSupport() blocks on a future
                // scheduled onto SF's main thread. Show what SF
                // threads are waiting in to prove/disprove that.
                {
                    DIR *pd = opendir("/proc");
                    if (pd) {
                        struct dirent *e;
                        while ((e = readdir(pd)) != NULL) {
                            if (e->d_name[0] < '0' || e->d_name[0] > '9') continue;
                            char cp[300], cb[256];
                            snprintf(cp, sizeof(cp), "/proc/%s/cmdline", e->d_name);
                            int fd = open(cp, O_RDONLY);
                            if (fd < 0) continue;
                            ssize_t n = read(fd, cb, sizeof(cb) - 1);
                            close(fd);
                            if (n <= 0) continue;
                            cb[n] = 0;
                            int is_hwc = strstr(cb, "composer") != NULL;
                            if (!strstr(cb, "surfaceflinger") && !is_hwc) continue;
                            int sf = atoi(e->d_name);
                            int binder_waits = 0;
                            char tp[300];
                            snprintf(tp, sizeof(tp), "/proc/%d/task", sf);
                            DIR *td = opendir(tp);
                            if (td) {
                                struct dirent *te;
                                while ((te = readdir(td)) != NULL) {
                                    if (te->d_name[0] < '0' || te->d_name[0] > '9') continue;
                                    char wp[300], wb[256], np[300], nb[256];
                                    snprintf(wp, sizeof(wp), "/proc/%d/task/%s/wchan", sf, te->d_name);
                                    snprintf(np, sizeof(np), "/proc/%d/task/%s/comm", sf, te->d_name);
                                    int wf = open(wp, O_RDONLY), nf = open(np, O_RDONLY);
                                    ssize_t wn = wf >= 0 ? read(wf, wb, sizeof(wb) - 1) : 0;
                                    ssize_t nn = nf >= 0 ? read(nf, nb, sizeof(nb) - 1) : 0;
                                    if (wf >= 0) close(wf);
                                    if (nf >= 0) close(nf);
                                    if (wn > 0) wb[wn] = 0; else wb[0] = 0;
                                    if (nn > 0) nb[nn] = 0; else nb[0] = 0;
                                    if (strstr(wb, "binder_ioctl") != NULL) binder_waits++;
                                    printf("SFWCHAN pid=%d(%s) tid=%s comm=%s wchan=%s\n",
                                           sf, is_hwc ? "hwc" : "sf",
                                           te->d_name, nb, wb);
                                    // Userspace stack via
                                    // /proc/<tid>/stack is kernel-only;
                                    // instead print the syscall + the
                                    // binder thread's current syscall
                                    // args from /proc/<tid>/syscall so a
                                    // futex/epoll/poll wait is visible
                                    // with its target as well.
                                    {
                                        char sp2[300], sb2[512];
                                        snprintf(sp2, sizeof(sp2), "/proc/%d/task/%s/syscall",
                                                 sf, te->d_name);
                                        int sfd = open(sp2, O_RDONLY);
                                        ssize_t sn = sfd >= 0 ? read(sfd, sb2, sizeof(sb2) - 1) : 0;
                                        if (sfd >= 0) close(sfd);
                                        if (sn > 0) {
                                            sb2[sn] = 0;
                                            printf("SFSYSCALL pid=%d tid=%s %s", sf, te->d_name, sb2);
                                            if (sb2[sn-1] != '\n') printf("\n");
                                        }
                                    }
                                    // Kernel stack for the main thread
                                    // and binder threads: the wait chain
                                    // (futex/epoll/binder) with sleep
                                    // depths userspace cannot show.
                                    if (sf == atoi(te->d_name) ||
                                        strstr(wb, "binder") != NULL) {
                                        char kp[300];
                                        snprintf(kp, sizeof(kp), "/proc/%d/task/%s/stack",
                                                 sf, te->d_name);
                                        int kfd = open(kp, O_RDONLY);
                                        if (kfd >= 0) {
                                            char kb[2048];
                                            ssize_t kn = read(kfd, kb, sizeof(kb) - 1);
                                            close(kfd);
                                            if (kn > 0) {
                                                kb[kn] = 0;
                                                int shown2 = 0;
                                                char *kl = kb;
                                                while (kl && *kl && shown2 < 6) {
                                                    char *keol = strchr(kl, '\n');
                                                    if (keol) *keol = 0;
                                                    printf("SFSTACK pid=%d tid=%s %s\n",
                                                           sf, te->d_name, kl);
                                                    shown2++;
                                                    kl = keol ? keol + 1 : NULL;
                                                }
                                            }
                                        }
                                    }
                                }
                                closedir(td);
                                // Starvation signature: several threads
                                // parked in binder_ioctl at once. Capture
                                // userspace stacks (bounded: 3 dumps/boot)
                                // — debuggerd stops threads briefly; it
                                // does not signal-kill the target.
                                if (binder_waits >= 3 && dumps_done < 3) {
                                    dumps_done++;
                                    run_debuggerd(sf, is_hwc ? "hwc" : "sf");
                                }
                            }
                            // No break: both SF and hwcomposer are
                            // sampled on every round (the first match
                            // in /proc order is not deterministic).
                        }
                    }
                    closedir(pd);
                    fflush(stdout);
                }
                // NOTE: do not SIGQUIT surfaceflinger here — it is
                // a `critical` init service, and signal 3 makes
                // init SIGKILL it (measured: zygote + bootanim
                // cascade restart). Its binder-side stack cannot
                // be captured this way; only system_server's ART
                // dump is safe to request.
                if (ss > 0) {
                    printf("SSDUMP sending SIGQUIT to system_server pid=%d\n", ss);
                    fflush(stdout);
                    kill(ss, SIGQUIT);
                    // ART writes the Java thread dump to tombstoned's
                    // trace_NN, not to logcat ("Traces for pid N
                    // written to: trace_NN"). Read it back here so the
                    // SyncRoot holder (thread "DisplayManager") is
                    // visible in the serial log.
                    sleep(4);
                    static const char *trace_paths[] = {
                        "/data/anr/trace_00", "/data/anr/traces.txt",
                        "/data/tombstones/trace_00", "/data/misc/trace_00",
                        "/data/tombstones/tombstone_00",
                    };
                    for (unsigned p = 0; p < sizeof(trace_paths) / sizeof(trace_paths[0]); p++) {
                        int tf = open(trace_paths[p], O_RDONLY);
                        if (tf < 0) continue;
                        printf("SSDUMP trace file %s:\n", trace_paths[p]);
                        char tb[4096];
                        ssize_t tn;
                        while ((tn = read(tf, tb, sizeof(tb) - 1)) > 0) {
                            tb[tn] = 0;
                            // Print only thread headers, state, held
                            // locks and display-related frames.
                            char *line = tb;
                            int in_interest = 0;
                            while (line && *line) {
                                char *eol = strchr(line, '\n');
                                if (eol) *eol = 0;
                                // Thread headers start with a quote:
                                // print the full sections for main and
                                // the DMS SyncRoot holder thread, plus
                                // lock lines anywhere.
                                if (line[0] == '"') {
                                    in_interest =
                                        strstr(line, "\"android.display\"") != NULL ||
                                        strstr(line, "\"main\"") != NULL ||
                                        strstr(line, "DisplayManager") != NULL;
                                }
                                if (in_interest ||
                                    strstr(line, "held by") != NULL ||
                                    strstr(line, "waiting to lock") != NULL ||
                                    strstr(line, "SyncRoot") != NULL ||
                                    strstr(line, "getBootDisplayMode") != NULL) {
                                    printf("SSDUMP| %s\n", line);
                                }
                                line = eol ? eol + 1 : NULL;
                            }
                        }
                        close(tf);
                        fflush(stdout);
                        break;
                    }
                }
                sleep(60);
            }
            _exit(0);
        }
        printf("LAUNCHER system_server dumper forked pid=%d\n", dpid);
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
