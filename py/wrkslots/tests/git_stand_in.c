/* The wrkslots tests' git stand-in (#2065; see git_stand_in.py, which compiles this file once
 * per test session with -DREAL_GIT and -DCALL_LOG).
 *
 * The real git runs in its own unprivileged user and PID namespace under a small init (PID 1
 * of that namespace). When git exits, the init exits, and the kernel kills whatever git left
 * behind before this process sees the init's exit, so nothing outlives the call. Exit codes,
 * signal deaths and termination signals sent to this process pass through.
 *
 * A child tries the namespace, because the attempt isn't reversible. A host can grant the
 * namespace and then refuse the uid map -- the hosted runner does exactly that -- and a
 * process that has unshared can't go back and run plain git as the caller. This process
 * therefore stays outside: the child either reports the errno that stopped it, before git
 * has run, and this process runs plain git instead, or it reports success and this process
 * forwards signals to it and translates how it ends. Each call appends "ns 0" or
 * "plain <errno>" to CALL_LOG, always before git can print anything. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

static const int forwarded[] = {SIGTERM, SIGINT, SIGHUP, SIGQUIT};
static volatile pid_t target;
static sigset_t caller_mask;

static void forward(int sig) {
    if (target > 0) kill(target, sig);
}

/* "ready" from git proves only that git has its own handler, not that any forwarder has
 * been scheduled since its fork. A signal in one of those windows loses the call
 * differently: the default action kills the outer process or the namespace child, and the
 * kernel drops a signal with no handler yet on a namespace init, so the call hangs until
 * git ends by itself. Every forwarder therefore inherits these signals blocked, which
 * makes the kernel hold one pending until the condition that can act on it -- a handler
 * and a target -- actually exists. */
static void block_forwarded(void) {
    sigset_t set;
    sigemptyset(&set);
    for (size_t i = 0; i < sizeof forwarded / sizeof forwarded[0]; i++)
        sigaddset(&set, forwarded[i]);
    sigprocmask(SIG_BLOCK, &set, &caller_mask);
}

static void restore_caller_mask(void) {
    sigprocmask(SIG_SETMASK, &caller_mask, NULL);
}

static void forward_signals(void) {
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = forward;
    sigemptyset(&action.sa_mask);
    for (size_t i = 0; i < sizeof forwarded / sizeof forwarded[0]; i++)
        sigaction(forwarded[i], &action, NULL);
    restore_caller_mask(); /* the handlers are in, so a pending signal forwards at once */
}

static int die_by(int sig) {
    signal(sig, SIG_DFL);
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, sig);
    sigprocmask(SIG_UNBLOCK, &set, NULL); /* the caller may have handed us this one blocked */
    kill(getpid(), sig);
    return 128 + sig;
}

static int write_file(const char *path, const char *text) {
    int fd = open(path, O_WRONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    size_t len = strlen(text);
    if (write(fd, text, len) != (ssize_t)len) {
        int saved = errno ? errno : EIO; /* a short write sets no errno of its own */
        close(fd);
        errno = saved;
        return -1;
    }
    return close(fd);
}

static void note_call(const char *how) {
    int saved = errno;
    const char *log = CALL_LOG; /* baked in: counted even when a test passes git a scrubbed environment */
    int fd = open(log, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
    if (fd < 0) return;
    char line[64];
    int len = snprintf(line, sizeof line, "%s %d\n", how, saved);
    if (len > 0 && write(fd, line, (size_t)len) < 0) { /* best effort */ }
    close(fd);
}

static int wait_for(pid_t pid) {
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) return -1;
    }
    return status;
}

static int plain_git(const char *real, char **argv, int refused) {
    errno = refused;
    note_call("plain");
    restore_caller_mask(); /* plain git gets exactly the mask the caller handed this process */
    execv(real, argv);
    perror("git stand-in: exec");
    return 127;
}

/* The namespace and the caller's own identity inside it, or the errno that refused either. */
static int enter_namespace(unsigned uid, unsigned gid) {
    if (unshare(CLONE_NEWUSER | CLONE_NEWPID) != 0) return errno;
    char map[64];
    snprintf(map, sizeof map, "%u %u 1", uid, uid);
    if (write_file("/proc/self/uid_map", map)) return errno;
    if (write_file("/proc/self/setgroups", "deny")) return errno;
    snprintf(map, sizeof map, "%u %u 1", gid, gid);
    return write_file("/proc/self/gid_map", map) ? errno : 0;
}

/* The child that owns the namespace. It reports through setup_fd before git exists -- the
 * errno that stopped it, or 0 -- so the parent's plain fallback can't run git twice. */
static int namespace_call(const char *real, char **argv, int setup_fd) {
    int result = enter_namespace((unsigned)getuid(), (unsigned)getgid());
    if (!result) {
        errno = 0;
        note_call("ns"); /* before the init forks, so "ready" from git implies the log line */
    }
    if (write(setup_fd, &result, sizeof result) != (ssize_t)sizeof result) return 127;
    close(setup_fd);
    if (result) return 127; /* the parent runs plain git once it has reaped this child */
    int note_pipe[2];
    if (pipe2(note_pipe, O_CLOEXEC) != 0) {
        perror("git stand-in: pipe");
        return 127;
    }
    pid_t init = fork();
    if (init < 0) {
        perror("git stand-in: fork");
        return 127;
    }
    if (init == 0) { /* PID 1 of the new namespace */
        close(note_pipe[0]);
        prctl(PR_SET_PDEATHSIG, SIGKILL); /* the namespace dies with this call */
        pid_t child = fork();
        if (child == 0) {
            restore_caller_mask(); /* the blocking is the forwarders', never git's */
            execv(real, argv);
            perror("git stand-in: exec");
            _exit(127);
        }
        if (child < 0) _exit(127);
        target = child;
        forward_signals();
        int status = wait_for(child);
        unsigned char note[2] = {'E', 127};
        if (status >= 0 && WIFSIGNALED(status)) {
            note[0] = 'S';
            note[1] = (unsigned char)WTERMSIG(status);
        } else if (status >= 0) {
            note[1] = (unsigned char)WEXITSTATUS(status);
        }
        if (write(note_pipe[1], note, 2) != 2) _exit(127);
        _exit(0); /* the kernel kills what is left in the namespace before this exit is reported */
    }
    close(note_pipe[1]);
    target = init;
    forward_signals();
    int status = wait_for(init);
    unsigned char note[2];
    ssize_t n;
    while ((n = read(note_pipe[0], note, 2)) < 0 && errno == EINTR) {
    }
    if (n != 2) /* the init itself was killed */
        return status >= 0 && WIFSIGNALED(status) ? die_by(WTERMSIG(status)) : 127;
    return note[0] == 'S' ? die_by(note[1]) : note[1];
}

int main(int argc, char **argv) {
    (void)argc;
    const char *real = REAL_GIT; /* baked in when the test session compiles this file */
    argv[0] = (char *)real;
    block_forwarded();
    int setup_pipe[2];
    if (pipe2(setup_pipe, O_CLOEXEC) != 0) return plain_git(real, argv, errno);
    pid_t caller = getpid();
    pid_t child = fork();
    if (child < 0) return plain_git(real, argv, errno);
    if (child == 0) {
        close(setup_pipe[0]);
        /* The init's own parent-death signal names this child, so this child has to die
         * with the call or a killed outer process would leave the namespace standing. */
        prctl(PR_SET_PDEATHSIG, SIGKILL);
        if (getppid() != caller) _exit(127); /* the call died before the prctl */
        return namespace_call(real, argv, setup_pipe[1]);
    }
    close(setup_pipe[1]);
    int result = 0;
    ssize_t n;
    while ((n = read(setup_pipe[0], &result, sizeof result)) < 0 && errno == EINTR) {
    }
    close(setup_pipe[0]);
    if (n != (ssize_t)sizeof result) { /* the child died without reporting; git never ran */
        wait_for(child);
        return 127;
    }
    if (result) {
        wait_for(child);
        return plain_git(real, argv, result);
    }
    target = child;
    forward_signals();
    int status = wait_for(child);
    if (status < 0) return 127;
    return WIFSIGNALED(status) ? die_by(WTERMSIG(status)) : WEXITSTATUS(status);
}
