/*
 * The VM check's syscall probe: attempt one privileged call against a target
 * process and report whether seccomp denied it with EPERM.
 *
 * Exit status is the answer: 0 = EPERM (denied), 1 = the call was reached
 * (allowed, or failed for a reason other than the filter), 2 = bad usage.
 * The unit is the shipped service file with only ExecStart replaced, so the
 * filter under test is exactly the one the package installs.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>

#ifndef KCMP_VM
#define KCMP_VM 1
#endif

int main(int argc, char **argv) {
    if (argc != 3) {
        return 2;
    }
    const char *mode = argv[1];
    pid_t target = (pid_t)strtol(argv[2], NULL, 10);
    long rc = -1;
    errno = 0;

    if (strcmp(mode, "ptrace") == 0) {
        rc = ptrace(PTRACE_SEIZE, target, NULL, NULL);
        if (rc == 0) {
            (void)ptrace(PTRACE_DETACH, target, NULL, NULL);
        }
    } else if (strcmp(mode, "vm_read") == 0) {
        char byte = 0;
        struct iovec local = {&byte, 1};
        struct iovec remote = {(void *)0x1000, 1};
        rc = syscall(SYS_process_vm_readv, target, &local, 1, &remote, 1, 0);
    } else if (strcmp(mode, "vm_write") == 0) {
        char byte = 0;
        struct iovec local = {&byte, 1};
        struct iovec remote = {(void *)0x1000, 1};
        rc = syscall(SYS_process_vm_writev, target, &local, 1, &remote, 1, 0);
    } else if (strcmp(mode, "pidfd") == 0) {
        int pidfd = (int)syscall(SYS_pidfd_open, target, 0);
        if (pidfd < 0) {
            rc = pidfd;
        } else {
            rc = syscall(SYS_pidfd_getfd, pidfd, 0, 0);
            if (rc >= 0) {
                close((int)rc);
            }
            close(pidfd);
        }
    } else if (strcmp(mode, "kcmp") == 0) {
        rc = syscall(SYS_kcmp, getpid(), getpid(), KCMP_VM, 0, 0);
    } else if (strcmp(mode, "privileged") == 0) {
        rc = setuid(getuid());
    } else if (strcmp(mode, "resources") == 0) {
        rc = setpriority(PRIO_PROCESS, 0, 0);
    } else {
        return 2;
    }

    int err = errno;
    printf("%s rc=%ld errno=%d\n", mode, rc, err);
    return err == EPERM ? 0 : 1;
}
