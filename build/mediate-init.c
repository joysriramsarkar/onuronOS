// build/mediate-init.c — guest PID 1 for the permission-mediation QEMU run.
//
// Mounts the basic filesystems the mediation test needs, runs the
// (musl-static) permission_mediation test binary as root — the
// sandbox launches unshare namespaces + seccomp-notify, which the
// unprivileged dev host cannot do — prints MEDIATION_RC, powers off.
// Test scaffolding only; see build/permission-mediation-test.py.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static void try_mount(const char *src, const char *tgt, const char *type) {
    mkdir(tgt, 0755);
    if (mount(src, tgt, type, 0, NULL) != 0) {
        printf("MEDIATE-INIT mount %s on %s FAILED errno=%d (%s)\n", type, tgt, errno,
               strerror(errno));
        fflush(stdout);
    }
}

int main(void) {
    printf("MEDIATE-INIT pid=%d uid=%d\n", getpid(), getuid());
    fflush(stdout);
    try_mount("proc", "/proc", "proc");
    try_mount("sysfs", "/sys", "sysfs");
    try_mount("devtmpfs", "/dev", "devtmpfs");
    mkdir("/var/tmp", 0777);
    mkdir("/tmp", 0777);

    pid_t child = fork();
    if (child == 0) {
        char *argv[] = {"/testbin/permission_mediation", "--test-threads=1", "--nocapture", NULL};
        char *envp[] = {"NILRT_MEDIATION_PROBE_SRC=/nilrt-permission-probe", "PATH=/usr/bin:/bin",
                        NULL};
        execve("/testbin/permission_mediation", argv, envp);
        printf("MEDIATE-INIT exec FAILED errno=%d (%s)\n", errno, strerror(errno));
        fflush(stdout);
        _exit(127);
    }
    int status = 0;
    waitpid(child, &status, 0);
    int rc = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + (WIFSIGNALED(status) ? WTERMSIG(status) : 0);
    printf("MEDIATION_RC=%d\n", rc);
    fflush(stdout);
    sync();
    reboot(RB_POWER_OFF);
    return rc;
}
