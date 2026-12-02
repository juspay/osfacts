/*
 * The VM check's syscall probe: attempt one privileged call against a target
 * process and report what happened.
 *
 * The shipped filter KILLS a forbidden call (SIGSYS); no errno is returned.
 * The exit status therefore covers both that (the process dies) and a filter
 * configured to return an error instead:
 *
 *   0 = the call returned EPERM (filtered; the return-error shape)
 *   1 = the call was reached and succeeded
 *   2 = bad usage
 *   3 = the call was reached and failed for another reason
 *   4 = baseline: no call was made, the process ran to completion
 *   5 = the call was reached and failed with EFAULT
 *
 * errno is read immediately after the tested call, before any cleanup call
 * can overwrite it.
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

static int verdict(const char *mode, long rc, int err) {
    printf("%s rc=%ld errno=%d\n", mode, rc, err);
    if (err == EPERM) {
        return 0;
    }
    if (err == EFAULT) {
        return 5;
    }
    if (rc >= 0) {
        return 1;
    }
    return 3;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        return 2;
    }
    const char *mode = argv[1];
    pid_t target = (pid_t)strtol(argv[2], NULL, 10);
    long rc = -1;
    int err = 0;

    if (strcmp(mode, "none") == 0) {
        printf("none rc=0 errno=0\n");
        return 4;
    }
    if (strcmp(mode, "ptrace") == 0) {
        errno = 0;
        rc = ptrace(PTRACE_SEIZE, target, NULL, NULL);
        err = errno;
        if (rc == 0) {
            (void)ptrace(PTRACE_DETACH, target, NULL, NULL);
        }
    } else if (strcmp(mode, "vm_read") == 0) {
        char byte = 0;
        struct iovec local = {&byte, 1};
        struct iovec remote = {(void *)0x1000, 1};
        errno = 0;
        rc = syscall(SYS_process_vm_readv, target, &local, 1, &remote, 1, 0);
        err = errno;
    } else if (strcmp(mode, "vm_write") == 0) {
        char byte = 0;
        struct iovec local = {&byte, 1};
        struct iovec remote = {(void *)0x1000, 1};
        errno = 0;
        rc = syscall(SYS_process_vm_writev, target, &local, 1, &remote, 1, 0);
        err = errno;
    } else if (strcmp(mode, "pidfd") == 0) {
        int pidfd = (int)syscall(SYS_pidfd_open, target, 0);
        err = errno;
        if (pidfd < 0) {
            rc = pidfd;
        } else {
            errno = 0;
            rc = syscall(SYS_pidfd_getfd, pidfd, 0, 0);
            err = errno;
            if (rc >= 0) {
                close((int)rc);
            }
            close(pidfd);
        }
    } else if (strcmp(mode, "kcmp") == 0) {
        errno = 0;
        rc = syscall(SYS_kcmp, getpid(), getpid(), KCMP_VM, 0, 0);
        err = errno;
    } else if (strcmp(mode, "privileged") == 0) {
        errno = 0;
        rc = setuid(getuid());
        err = errno;
    } else if (strcmp(mode, "resources") == 0) {
        errno = 0;
        rc = setpriority(PRIO_PROCESS, 0, 0);
        err = errno;
    } else {
        return 2;
    }

    return verdict(mode, rc, err);
}
