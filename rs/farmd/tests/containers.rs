//! Per-job container proof (#3008 job-farm-prototype): a locally built
//! scratch image (no pull, isolated Podman storage) run by pinned digest
//! through a real farm, custody on cancel/timeout, named negatives, a
//! fake-Docker CLI contract (Docker is unproven live), and doctor.
//! Skips by name where Podman or a C compiler is absent.

// Not on Windows: per-job containers and doctor are worker machinery, refused on Windows.
#![cfg(not(windows))]

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_farmd");
/// See the governor suite: a pinned fuse2fs the gate probes and the
/// governed config names, unset for `PATH` discovery.
fn test_fuse2fs() -> Option<PathBuf> {
    std::env::var_os("FARMD_TEST_FUSE2FS_PATH").map(PathBuf::from)
}
static N: AtomicU64 = AtomicU64::new(0);

struct Farm {
    dir: PathBuf,
    server: Option<Child>,
    addr: String,
    key: String,
    tokens: BTreeMap<String, String>,
    workers: Vec<Child>,
}
impl Drop for Farm {
    fn drop(&mut self) {
        for c in &mut self.workers {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(c) = &mut self.server {
            let _ = c.kill();
            let _ = c.wait();
        }
        // Rootless overlay files carry mapped uids; unshare removes them.
        let _ = Command::new("podman")
            .args(["unshare", "rm", "-rf"])
            .arg(&self.dir)
            .env_remove("CONTAINERS_STORAGE_CONF")
            .env_remove("CONTAINERS_CONF_OVERRIDE")
            .status();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "hang backstop: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}
impl Farm {
    fn new(name: &str) -> Farm {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let dir = Path::new(&base).join(format!(
            "farmd-box-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut farm = Farm {
            dir,
            server: None,
            addr: String::new(),
            key: String::new(),
            tokens: BTreeMap::new(),
            workers: vec![],
        };
        for (id, role) in [("me", "submitter"), ("w1", "worker")] {
            let out = Command::new(BIN)
                .args(["token", "mint", "--state"])
                .arg(farm.dir.join("state"))
                .args(["--id", id, "--role", role])
                .output()
                .unwrap();
            assert!(out.status.success());
            let token = String::from_utf8(out.stdout).unwrap().trim().to_string();
            let f = farm.dir.join(format!("{id}.token"));
            std::fs::write(&f, &token).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
            farm.tokens.insert(id.into(), token);
        }
        let err = std::fs::File::create(farm.dir.join("server.err")).unwrap();
        let mut child = Command::new(BIN)
            .args(["serve", "--state"])
            .arg(farm.dir.join("state"))
            .args(["--listen", "127.0.0.1:0", "--lease-ms", "8000"])
            .stdout(Stdio::piped())
            .stderr(err)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        farm.addr = v["listening"].as_str().unwrap().into();
        farm.key = v["server_key"].as_str().unwrap().into();
        farm.server = Some(child);
        farm
    }
    fn call(&self, verb: &str, body: Value) -> Value {
        farmd::request(
            &self.addr,
            &self.key,
            Some(&self.tokens["me"]),
            verb,
            body,
            &[],
        )
        .unwrap()
        .0
    }
    fn config(&self, profiles: Value) -> PathBuf {
        let cfg = json!({"state_dir": self.dir.join("w1-state"), "slots": 2, "cpus": 8,
            "memory_bytes": 8_000_000_000u64, "disk_bytes": 20_000_000_000u64,
            "poll_ms": 50, "renew_ms": 100, "profiles": profiles});
        let f = self.dir.join("w1.json");
        std::fs::write(&f, cfg.to_string()).unwrap();
        f
    }
    fn worker(&mut self, profiles: Value) {
        let f = self.config(profiles);
        let c = self.spawn_worker(&f, None);
        self.workers.push(c);
    }
    fn spawn_worker(&self, f: &Path, cwd: Option<&Path>) -> Child {
        let err = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("w1.err"))
            .unwrap();
        let mut c = Command::new(BIN);
        c.args(["worker", "--config"])
            .arg(f)
            .args([
                "--server",
                &self.addr,
                "--server-key",
                &self.key,
                "--token-file",
            ])
            .arg(self.dir.join("w1.token"))
            .stderr(err);
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        // Ambient runtime env is a test's explicit subject or absent.
        clean_env(&mut c);
        // A proxy environment the worker must never pass to a job:
        // Podman copies it in by default, networkless included.
        for k in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"] {
            c.env(k, "http://user:secret@proxy.invalid:8080");
        }
        c.env("NO_PROXY", "internal.invalid")
            .env("no_proxy", "internal.invalid");
        c.spawn().unwrap()
    }
    fn submit(&self, key: &str, profile: &str, timeout: u64) -> String {
        self.submit_milli(key, profile, timeout, 1000)
    }
    fn submit_milli(&self, key: &str, profile: &str, timeout: u64, milli: u64) -> String {
        self.submit_milli_memory(key, profile, timeout, milli, 67_108_864)
    }
    fn submit_milli_memory(
        &self,
        key: &str,
        profile: &str,
        timeout: u64,
        milli: u64,
        memory: u64,
    ) -> String {
        self.call(
            "submit",
            json!({"idempotency_key": key, "label": key, "class": "ci", "profile": profile,
                "input": {"kind": "none"},
                "resources": {"cpus": milli.div_ceil(1000), "cpu_millicores": milli,
                    "memory_bytes": memory, "disk_bytes": 0, "exclusive": false},
                "requirements": [], "timeout_secs": timeout, "max_attempts": 1, "outputs": ["out.txt"]}),
        )["job"]["id"]
            .as_str()
            .unwrap()
            .into()
    }
    /// What a job actually said, for an assertion that would
    /// otherwise report only its state. The hosted nproc case
    /// failed four runs running with a 93-byte log nobody printed,
    /// so its error never reached anyone who could act on it.
    fn job_evidence(&self, id: &str, s: &Value) -> String {
        let log = farmd::request(
            &self.addr,
            &self.key,
            Some(&self.tokens["me"]),
            "get-log",
            json!({"job_id": id, "offset": 0}),
            &[],
        )
        .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_else(|e| format!("<log unreadable: {e}>"));
        let out = if s["job"]["artifacts"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            self.out_text(id, s)
        } else {
            "<no out.txt>".into()
        };
        format!("log={log:?} out={out:?}")
    }
    fn out_text(&self, id: &str, s: &Value) -> String {
        let (_, bytes) = farmd::request(
            &self.addr,
            &self.key,
            Some(&self.tokens["me"]),
            "get-blob",
            json!({"job_id": id, "sha256": s["job"]["artifacts"][0]["sha256"]}),
            &[],
        )
        .unwrap();
        String::from_utf8(bytes).unwrap()
    }
    fn wait_state(&self, id: &str, states: &[&str]) -> Value {
        wait_until(&format!("{id} in {states:?}"), || {
            let s = self.call("status", json!({"job_id": id}));
            states.contains(&s["job"]["state"].as_str()?).then_some(s)
        })
    }
}
fn profile(argv: Vec<String>, executor: Value) -> Value {
    json!({"argv": argv, "classes": ["ci"], "executor": executor})
}
fn pinned(mut p: Value) -> Value {
    p["cpuset"] = json!(true);
    p
}
fn run(cmd: &mut Command) -> std::process::Output {
    clean_env(cmd).output().unwrap()
}

const GUEST: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <net/if.h>
#include <sys/wait.h>
#include <errno.h>
#include <fcntl.h>
#include <dirent.h>
#include <sys/stat.h>
#include <sys/ioctl.h>
#include <sys/sysmacros.h>
static void dump(FILE *f, const char *dir, const char *name) {
    char path[640], buf[256] = "unreadable";
    snprintf(path, sizeof path, "%s/%s", dir, name);
    FILE *g = fopen(path, "r");
    if (g) { if (!fgets(buf, sizeof buf, g)) strcpy(buf, "empty"); fclose(g); }
    buf[strcspn(buf, "\n")] = 0;
    fprintf(f, "%s=%s\n", name, buf);
}
static void cgroup_dir(char *dir, size_t n) {
    /* The container's own cgroup: its private root, or the path
       /proc/self/cgroup names where the namespace is shared. */
    char line[512] = "";
    snprintf(dir, n, "/sys/fs/cgroup");
    FILE *c = fopen("/proc/self/cgroup", "r");
    if (c && fgets(line, sizeof line, c) && !strncmp(line, "0::", 3)) {
        line[strcspn(line, "\n")] = 0;
        if (strcmp(line + 3, "/")) snprintf(dir, n, "/sys/fs/cgroup%s", line + 3);
    }
    if (c) fclose(c);
    char probe[640]; snprintf(probe, sizeof probe, "%s/cpu.max", dir);
    if (access(probe, R_OK)) snprintf(dir, n, "/sys/fs/cgroup");
}
int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "heart")) {
        for (long n = 0;; n++) {
            FILE *f = fopen("/work/heart", "w"); fprintf(f, "%ld", n); fclose(f);
            usleep(50000);
        }
    }
    if (argc > 1 && !strcmp(argv[1], "hog")) {
        size_t n = 512UL * 1024 * 1024;
        char *x = malloc(n);
        for (size_t i = 0; x && i < n; i += 4096) x[i] = 1;
        printf("hog survived %zu\n", n); return 0;
    }
    if (argc > 1 && !strcmp(argv[1], "disk")) {
        FILE *f = fopen("/work/big", "wb"); long n = 0; char buf[1048576];
        memset(buf, 'x', sizeof buf);
        while (fwrite(buf, 1, sizeof buf, f) == sizeof buf && !fflush(f) && !fsync(fileno(f))) n += sizeof buf;
        printf("ENOSPC=%d wrote=%ld\n", errno, n); return 0;
    }
    if (argc > 1 && !strcmp(argv[1], "long")) {
        FILE *f = fopen("/work/started", "w"); fputs("1", f); fclose(f);
        for (;;) sleep(60);
    }
    if (argc > 1 && !strcmp(argv[1], "nproc")) {
        char dir[512]; cgroup_dir(dir, sizeof dir);
        FILE *f = fopen("/work/out.txt", "w");
        dump(f, dir, "cpu.max"); dump(f, dir, "cpuset.cpus");
        dump(f, dir, "cpuset.cpus.effective");
        dump(f, dir, "memory.max"); dump(f, dir, "memory.swap.max");
        dump(f, dir, "pids.max");
        char w[640]; snprintf(w, sizeof w, "%s/cpu.max", dir);
        int fd = open(w, O_WRONLY);
        fprintf(f, "cgroup_write_errno=%d\ndelegated=%s\n", fd < 0 ? errno : 0,
            (getenv("FARMD_DELEGATED_CGROUP") || getenv("DAGRUN_DELEGATED_CGROUP")) ? "set" : "unset");
        if (fd >= 0) close(fd);
        fprintf(f, "OMP_NUM_THREADS=%s\nRAYON_NUM_THREADS=%s\n"
                   "TOKIO_WORKER_THREADS=%s\nCARGO_BUILD_JOBS=%s\nMAKEFLAGS=%s\n",
            getenv("OMP_NUM_THREADS") ?: "unset", getenv("RAYON_NUM_THREADS") ?: "unset",
            getenv("TOKIO_WORKER_THREADS") ?: "unset", getenv("CARGO_BUILD_JOBS") ?: "unset",
            getenv("MAKEFLAGS") ?: "unset");
        fprintf(f, "proxy=%s\nhosts=%d\n",
            (getenv("http_proxy") || getenv("HTTP_PROXY") || getenv("https_proxy") ||
             getenv("HTTPS_PROXY") || getenv("NO_PROXY") || getenv("no_proxy"))
                ? "set" : "unset",
            access("/etc/hosts", F_OK) == 0);
        fputs("nproc=", f); fflush(f);
        if (!fork()) { dup2(fileno(f), 1);
            /* nproc itself, the way a build tool starts it. The
               image carries the bundled loader at the interpreter
               path its ELF names, and LD_LIBRARY_PATH points that
               loader at the bundled libraries, so the kernel sees
               /nproc as the program. Starting the loader by hand
               instead left /proc/self/exe naming the loader, which
               is no way to ask a multicall coreutils -- what the
               hosted runner's nproc is -- to be nproc. */
            setenv("LD_LIBRARY_PATH", "/guest-lib", 1);
            execl("/nproc", "nproc", (char *)0); _exit(127); }
        int st = 0; wait(&st); fclose(f);
        return WIFEXITED(st) && !WEXITSTATUS(st) ? 0 : 3;
    }
    if (argc > 1 && !strcmp(argv[1], "planted")) {
        FILE *f = fopen("/work/out.txt", "w");
        const char *ns[] = {"pid", "ipc", "uts", "cgroup", "net", "user", 0};
        for (int i = 0; ns[i]; i++) {
            char path[64], link[128] = "unreadable";
            snprintf(path, sizeof path, "/proc/self/ns/%s", ns[i]);
            ssize_t n = readlink(path, link, sizeof link - 1);
            if (n >= 0) link[n] = 0;
            fprintf(f, "ns.%s=%s\n", ns[i], link);
        }
        FILE *ro = fopen("/escape", "w");
        fprintf(f, "pid=%d planted=%d planted2=%d planted_dev=%d root_writable=%d\n",
            (int)getpid(), access("/planted", F_OK) == 0,
            access("/planted2", F_OK) == 0, access("/dev/planted-dev", F_OK) == 0,
            ro != 0);
        fprintf(f, "env_planted=%s\nenv_host=%s\nproxy=%s\npath=%s\nomp=%s\n",
            getenv("FARMD_PLANTED") ?: "unset",
            getenv("FARMD_PLANTED_HOST") ?: "unset",
            (getenv("http_proxy") || getenv("HTTP_PROXY")) ? "set" : "unset",
            getenv("PATH") ?: "unset", getenv("OMP_NUM_THREADS") ?: "unset");
        FILE *s = fopen("/proc/self/status", "r"); char line[256];
        while (s && fgets(line, sizeof line, s))
            if (!strncmp(line, "CapEff:", 7) || !strncmp(line, "CapBnd:", 7)
                || !strncmp(line, "NoNewPrivs:", 11)) fputs(line, f);
        if (s) fclose(s);
        char dir[512]; cgroup_dir(dir, sizeof dir);
        dump(f, dir, "cpu.max"); dump(f, dir, "memory.max");
        dump(f, dir, "memory.high"); dump(f, dir, "pids.max");
        char ifs[256] = "";
        struct if_nameindex *ix = if_nameindex();
        if (ix) { for (int i = 0; ix[i].if_index; i++) { strcat(ifs, ix[i].if_name); strcat(ifs, ","); } }
        fprintf(f, "ifs=%s\nhosts=%d\n", ifs, access("/etc/hosts", F_OK) == 0);
        fclose(f); return 0;
    }
    if (argc > 1 && !strcmp(argv[1], "kvm")) {
        FILE *f = fopen("/work/out.txt", "w");
        struct stat st; int ls = lstat("/dev/kvm", &st);
        fprintf(f, "lstat=%d errno=%d char=%d rdev=%u:%u mode=%04o uid=%d gid=%d\n",
            ls, ls ? errno : 0, ls ? 0 : S_ISCHR(st.st_mode),
            ls ? 0 : major(st.st_rdev), ls ? 0 : minor(st.st_rdev),
            ls ? 0 : st.st_mode & 07777, ls ? -1 : (int)st.st_uid, ls ? -1 : (int)st.st_gid);
        int fd = open("/dev/kvm", O_RDWR | O_CLOEXEC);
        int oe = fd < 0 ? errno : 0, api = -1, vm = -1, ve = 0;
        if (fd >= 0) {
            api = ioctl(fd, 0xAE00, 0L); /* KVM_GET_API_VERSION */
            vm = ioctl(fd, 0xAE01, 0L); /* KVM_CREATE_VM, closed at once */
            ve = vm < 0 ? errno : 0;
            if (vm >= 0) close(vm);
            close(fd);
        }
        fprintf(f, "open=%d errno=%d api=%d create_vm=%d vm_errno=%d\n",
            fd >= 0, oe, api, vm >= 0, ve);
        fprintf(f, "self uid=%d gid=%d groups=", getuid(), getgid());
        gid_t g[64]; int ng = getgroups(64, g);
        for (int i = 0; i < ng; i++) fprintf(f, "%d,", g[i]);
        fputs("\n", f);
        FILE *s = fopen("/proc/self/status", "r"); char line[256];
        while (s && fgets(line, sizeof line, s))
            if (!strncmp(line, "CapEff:", 7) || !strncmp(line, "NoNewPrivs:", 11)
                || !strncmp(line, "Seccomp:", 8)) fputs(line, f);
        if (s) fclose(s);
        char ifs[256] = "";
        struct if_nameindex *ix = if_nameindex();
        if (ix) { for (int i = 0; ix[i].if_index; i++) { strcat(ifs, ix[i].if_name); strcat(ifs, ","); } }
        int mk = mknod("/work/node", S_IFCHR | 0666, makedev(10, 232));
        FILE *ro = fopen("/escape", "w");
        fprintf(f, "ifs=%s mem=%d planted=%d root_writable=%d mknod=%d mknod_errno=%d\n",
            ifs, access("/dev/mem", F_OK) == 0, access("/planted", F_OK) == 0,
            ro != 0, mk == 0, mk ? errno : 0);
        fputs("dev=", f);
        DIR *d = opendir("/dev"); struct dirent *e;
        char names[64][64]; int n = 0;
        while (d && (e = readdir(d)) && n < 64)
            if (e->d_name[0] != '.') snprintf(names[n++], 64, "%s", e->d_name);
        for (int i = 0; i < n; i++) for (int j = i + 1; j < n; j++)
            if (strcmp(names[i], names[j]) > 0) { char t[64]; strcpy(t, names[i]); strcpy(names[i], names[j]); strcpy(names[j], t); }
        for (int i = 0; i < n; i++) fprintf(f, "%s,", names[i]);
        fputs("\n", f); fclose(f); return 0;
    }
    char ifs[256] = "";
    struct if_nameindex *ix = if_nameindex();
    if (ix) { for (int i = 0; ix[i].if_index; i++) { strcat(ifs, ix[i].if_name); strcat(ifs, ","); } }
    FILE *ro = fopen("/checkout/escape", "w");
    FILE *f = fopen("/work/out.txt", "w");
    fprintf(f, "planted=%d socket=%d checkout_writable=%d ifs=%s\n",
        access(argv[2], F_OK) == 0, access(argv[3], F_OK) == 0, ro != 0, ifs);
    fclose(f); puts("guest-log"); return 0;
}
"#;

/// The host's real `nproc`, copied into the scratch image: the
/// container proof runs the binary a build tool would, not a probe
/// farmd wrote to agree with itself.
fn host_nproc() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join("nproc"))
        .find(|p| p.is_file())
}

/// The linker's ambient environment is the toolchain's, not the
/// test's: an inherited `LD_LIBRARY_PATH` sends `ldd` to a libc
/// outside the loader's search path, and copying that host path
/// verbatim builds an image whose loader can't find its own libc.
fn clean_linker_env(c: &mut Command) -> &mut Command {
    for k in [
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "LD_AUDIT",
        "LD_RUN_PATH",
        "LIBRARY_PATH",
    ] {
        c.env_remove(k);
    }
    c
}

/// `ldd` output as (name, host path) pairs. The vDSO has no file and
/// drops out; an unresolved library is a broken closure, not a line
/// to step over, because stepping over it builds an image that only
/// fails when the guest starts.
fn ldd_closure(ldd: &str) -> Vec<(String, PathBuf)> {
    assert!(!ldd.contains("not found"), "ldd closure:\n{ldd}");
    ldd.lines()
        .filter_map(|line| {
            let line = line.trim();
            if let Some((name, rest)) = line.split_once(" => ") {
                let path = rest.split_whitespace().next()?;
                path.starts_with('/')
                    .then(|| (name.to_string(), PathBuf::from(path)))
            } else {
                // A binary's own interpreter stands alone, with no
                // arrow; anything else here is the vDSO.
                let path = line.split_whitespace().next()?;
                path.starts_with('/')
                    .then(|| (path.to_string(), PathBuf::from(path)))
            }
        })
        .collect()
}

/// Where one closure entry lands in the image, or None for a host
/// interpreter, which `interpreter_dest` places instead. Library
/// names decide their destination, never the host path, so the
/// layout inside can't drift with the host's library directories.
fn bundle_dest(name: &str) -> Option<PathBuf> {
    if name == "/guest-ld.so" {
        Some(PathBuf::from("guest-ld.so"))
    } else if name.starts_with('/') {
        None
    } else {
        assert!(
            Path::new(name).file_name().is_some_and(|f| f == name),
            "ldd name {name:?} isn't a library name"
        );
        Some(Path::new("guest-lib").join(name))
    }
}

/// Where nproc's own interpreter has to stand for the kernel to
/// start `/nproc` directly: the path its ELF names, which is the
/// one absolute entry in its closure. This is the single host path the
/// image recreates, and it has to, because the alternative is
/// starting the loader by hand and leaving the program's own
/// identity -- `/proc/self/exe`, and with it whatever a multicall
/// binary makes of itself -- naming that loader. Anything that
/// isn't a plain absolute path refuses here rather than writing
/// outside the build context.
fn interpreter_dest(name: &str) -> Option<PathBuf> {
    if !name.starts_with('/') {
        return None;
    }
    let rel = Path::new(name.strip_prefix('/').unwrap());
    assert!(
        rel.components()
            .all(|c| matches!(c, std::path::Component::Normal(_))),
        "interpreter {name:?} isn't a plain absolute path"
    );
    Some(rel.to_path_buf())
}

/// Build a scratch image locally; None (with the reason printed) where
/// Podman, a compiler, or rootless builds are unavailable. No pull.
///
/// The guest carries its loader and libraries at fixed in-image
/// paths rather than mirroring the host's. A static guest would be
/// simpler still, but static libc isn't installed everywhere this
/// runs, and a fallback would leave the dynamic path — the one that
/// broke — as the untested one on exactly those boxes. Naming
/// `/guest-ld.so` as the interpreter and `/guest-lib` as the rpath
/// means nothing at runtime consults a search path, a cache, or the
/// host's layout. The real host `nproc` keeps its identity instead:
/// the same loader also stands at the interpreter path its ELF
/// names, so the kernel starts `/nproc` itself and only its
/// libraries come from `/guest-lib`.
fn scratch_image(dir: &Path, storage: &Path) -> Option<String> {
    let ctx = dir.join("ctx");
    std::fs::create_dir_all(ctx.join("guest-lib")).unwrap();
    std::fs::write(dir.join("guest.c"), GUEST).unwrap();
    let mut cmd = Command::new("cc");
    cmd.args([
        "-O2",
        "-Wl,--dynamic-linker,/guest-ld.so",
        "-Wl,-rpath,/guest-lib",
        "-Wl,--disable-new-dtags",
        "-o",
    ])
    .arg(ctx.join("guest"))
    .arg(dir.join("guest.c"));
    let cc = run(clean_linker_env(&mut cmd));
    if !cc.status.success() {
        eprintln!(
            "SKIP container proof: cc: {}",
            String::from_utf8_lossy(&cc.stderr)
        );
        return None;
    }
    if let Some(n) = host_nproc() {
        std::fs::copy(&n, ctx.join("nproc")).unwrap();
    }
    for bin in ["guest", "nproc"] {
        if !ctx.join(bin).exists() {
            continue;
        }
        let mut cmd = Command::new("ldd");
        cmd.arg(ctx.join(bin));
        let ldd = run(clean_linker_env(&mut cmd));
        let text = String::from_utf8_lossy(&ldd.stdout).into_owned();
        assert!(
            ldd.status.success(),
            "ldd {bin}: {text}{}",
            String::from_utf8_lossy(&ldd.stderr)
        );
        let mut bundled = 0;
        let mut interpreter = None;
        for (name, src) in ldd_closure(&text) {
            if bin == "nproc" {
                if let Some(rel) = interpreter_dest(&name) {
                    assert!(
                        interpreter.replace(rel).is_none(),
                        "nproc closure names two interpreters:\n{text}"
                    );
                    continue;
                }
            }
            let Some(rel) = bundle_dest(&name) else {
                continue;
            };
            let dst = ctx.join(&rel);
            // The guest goes first and wins a shared name: its loader
            // and libc are one matched pair, and an nproc whose rpath
            // resolves a different libc mustn't replace half of it.
            if dst.exists() {
                continue;
            }
            std::fs::copy(&src, &dst).unwrap();
            assert!(
                std::fs::metadata(&dst).unwrap().len() > 0,
                "bundled {} is empty",
                rel.display()
            );
            bundled += 1;
        }
        // The guest's closure is the image's contract: its loader
        // plus at least libc. Anything less refuses here, with the
        // ldd text, instead of inside a container assertion.
        if bin == "guest" {
            assert!(
                ctx.join("guest-ld.so").is_file() && bundled >= 2,
                "guest closure bundled {bundled} files:\n{text}"
            );
        }
        // The guest went first, so its loader is already in the
        // context: nproc gets that same loader at its own
        // interpreter path, never the host file the closure named,
        // because the loader and the libc beside it are one matched
        // pair. A closure with no interpreter at all refuses here,
        // since a direct exec could only fail inside the container.
        if bin == "nproc" {
            let rel = interpreter
                .unwrap_or_else(|| panic!("nproc closure names no interpreter:\n{text}"));
            let dst = ctx.join(&rel);
            if rel != Path::new("guest-ld.so") {
                std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
                std::fs::copy(ctx.join("guest-ld.so"), &dst).unwrap();
            }
            assert!(
                std::fs::metadata(&dst).unwrap().len() > 0,
                "bundled interpreter {} is empty",
                rel.display()
            );
        }
    }
    std::fs::write(ctx.join("Containerfile"), "FROM scratch\nCOPY . /\n").unwrap();
    let podman = |args: &[&str]| {
        let mut c = Command::new("podman");
        c.arg("--root")
            .arg(storage.join("root"))
            .arg("--runroot")
            .arg(storage.join("run"))
            .args(args);
        run(&mut c)
    };
    let b = {
        let mut c = Command::new("podman");
        c.arg("--root")
            .arg(storage.join("root"))
            .arg("--runroot")
            .arg(storage.join("run"))
            .args(["build", "-q", "-t", "localhost/farmd-guest"])
            .arg(&ctx);
        run(&mut c)
    };
    if !b.status.success() {
        eprintln!(
            "SKIP container proof: podman build: {}",
            String::from_utf8_lossy(&b.stderr)
        );
        return None;
    }
    let d = podman(&[
        "image",
        "inspect",
        "localhost/farmd-guest",
        "--format",
        "{{.Digest}}",
    ]);
    let digest = String::from_utf8(d.stdout).unwrap().trim().to_string();
    assert!(digest.starts_with("sha256:"), "{digest}");
    Some(format!("localhost/farmd-guest@{digest}"))
}

/// The bundle layout doesn't follow the host (#3112
/// farmd-executor-idmap), one path excepted: a libc `ldd` found
/// through an ambient library path and a multiarch directory both
/// land where the guest's interpreter and rpath already point,
/// which is the case that used to start a container with a loader
/// and no findable libc, while nproc's interpreter keeps the path
/// its ELF names so the kernel can start it directly.
#[test]
fn guest_bundle_ignores_host_library_paths() {
    let guest = "\tlinux-vdso.so.1 (0x00007f0000000000)\n\
        \tlibc.so.6 => /opt/elsewhere/lib/libc.so.6 (0x00007f0000000000)\n\
        \t/guest-ld.so => /lib64/ld-linux-x86-64.so.2 (0x00007f0000000000)\n";
    assert_eq!(
        ldd_closure(guest)
            .iter()
            .map(|(name, src)| (bundle_dest(name), src.clone()))
            .collect::<Vec<_>>(),
        vec![
            (
                Some(PathBuf::from("guest-lib/libc.so.6")),
                PathBuf::from("/opt/elsewhere/lib/libc.so.6")
            ),
            (
                Some(PathBuf::from("guest-ld.so")),
                PathBuf::from("/lib64/ld-linux-x86-64.so.2")
            ),
        ]
    );
    // nproc keeps its host interpreter in ldd's output. Its
    // libraries still land by name, while that one absolute entry
    // names where the bundled loader has to stand for the kernel
    // to start /nproc itself, in either spelling ldd uses.
    let nproc = "\tlinux-vdso.so.1 (0x00007f0000000000)\n\
        \tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f0000000000)\n\
        \t/lib64/ld-linux-x86-64.so.2 (0x00007f0000000000)\n";
    assert_eq!(
        ldd_closure(nproc)
            .iter()
            .filter_map(|(name, _)| bundle_dest(name))
            .collect::<Vec<_>>(),
        vec![PathBuf::from("guest-lib/libc.so.6")]
    );
    for line in [
        nproc,
        "\tlibc.so.6 => /lib64/libc.so.6 (0x00007f0000000000)\n\
         \t/nix/store/abc-glibc/lib/ld-linux-x86-64.so.2 => \
         /nix/store/abc-glibc/lib64/ld-linux-x86-64.so.2 (0x00007f0000000000)\n",
    ] {
        let found: Vec<PathBuf> = ldd_closure(line)
            .iter()
            .filter_map(|(name, _)| interpreter_dest(name))
            .collect();
        assert_eq!(found.len(), 1, "{line}");
        assert!(
            found[0].ends_with("ld-linux-x86-64.so.2") && !found[0].is_absolute(),
            "{found:?}"
        );
    }
    assert_eq!(interpreter_dest("libc.so.6"), None);
    assert!(std::panic::catch_unwind(|| interpreter_dest("/../escape.so")).is_err());
    assert!(std::panic::catch_unwind(|| { ldd_closure("\tlibc.so.6 => not found\n") }).is_err());
}

fn containers_left(storage: &Path) -> String {
    let mut c = Command::new("podman");
    c.arg("--root")
        .arg(storage.join("root"))
        .arg("--runroot")
        .arg(storage.join("run"))
        .args(["ps", "-a", "--format", "{{.ID}} {{.Image}}"]);
    String::from_utf8(run(&mut c).stdout)
        .unwrap()
        .trim()
        .to_string()
}

/// Controllers the real Podman reports for this storage, from the
/// same `info --format json` call (and `host.cgroupControllers`
/// field) farmd's preflight reads. A probe failure is a test
/// failure, not a skip: the boxed job already ran through it.
fn podman_controllers(storage: &Path) -> Vec<String> {
    let mut c = Command::new("podman");
    c.arg("--root")
        .arg(storage.join("root"))
        .arg("--runroot")
        .arg(storage.join("run"))
        .args(["info", "--format", "json"]);
    let out = run(&mut c);
    assert!(
        out.status.success(),
        "podman info: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).expect("podman info is not JSON");
    v["host"]["cgroupControllers"]
        .as_array()
        .expect("podman info lacks host.cgroupControllers")
        .iter()
        .map(|x| x.as_str().expect("controller not a string").to_string())
        .collect()
}

#[test]
fn podman_job_custody_and_negatives() {
    if Command::new("podman").arg("--version").output().is_err() {
        eprintln!("SKIP container proof: no podman");
        return;
    }
    let mut farm = Farm::new("podman");
    let storage = farm.dir.join("storage");
    let Some(image) = scratch_image(&farm.dir, &storage) else {
        return;
    };
    let planted = farm.dir.join("planted-secret.txt");
    std::fs::write(&planted, "host only").unwrap();
    let sock = farm.dir.join("runtime.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let ex =
        |img: &str| json!({"kind": "podman", "image": img, "pids": 32, "storage_root": storage});
    let argv = |mode: &str| {
        vec![
            "/guest".into(),
            mode.into(),
            planted.to_string_lossy().into_owned(),
            sock.to_string_lossy().into_owned(),
        ]
    };
    let missing = format!("localhost/absent@sha256:{}", "0".repeat(64));
    // A deterministic OCI runner stand-in: inspect works, jobs refuse.
    let oci = farm.dir.join("oci-runner");
    std::fs::write(
        &oci,
        "#!/bin/sh\necho 'reference: pinned'\necho 'digest: sha256:x'\n",
    )
    .unwrap();
    std::fs::set_permissions(&oci, std::fs::Permissions::from_mode(0o755)).unwrap();
    farm.worker(json!({
        "boxed": profile(argv("quick"), ex(&image)),
        "long": profile(argv("long"), ex(&image)),
        "nproc": profile(argv("nproc"), ex(&image)),
        "nproc-pinned": pinned(profile(argv("nproc"), ex(&image))),
        "missing": profile(argv("quick"), ex(&missing)),
        "absent": profile(argv("quick"), json!({"kind": "podman", "image": image,
            "binary": "/nonexistent/podman", "storage_root": storage})),
        "ocirunner": profile(argv("quick"), json!({"kind": "oci-runner", "image": image,
            "binary": oci.to_string_lossy()})),
    }));

    let id = farm.submit("boxed", "boxed", 60);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let art = &s["job"]["artifacts"][0];
    assert_eq!(art["path"], "out.txt");
    let (_, bytes) = farmd::request(
        &farm.addr,
        &farm.key,
        Some(&farm.tokens["me"]),
        "get-blob",
        json!({"job_id": id, "sha256": art["sha256"]}),
        &[],
    )
    .unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert_eq!(farmd::sha256_hex(&bytes), art["sha256"].as_str().unwrap());
    assert!(
        text.contains("planted=0 socket=0 checkout_writable=0"),
        "{text}"
    );
    assert!(!text.contains("eth"), "network interface present: {text}");
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("gone: true"),
        "{s}"
    );
    assert_eq!(containers_left(&storage), "");

    // Fractional CPU inside a real container. Default: the quota
    // bounds CPU time and the thread caps name the ceil width, while
    // nproc is free to report the host (printed, not asserted: an
    // ancestor set may already be narrow). Opted in, the cpuset
    // makes the host's own nproc report that width, not this box.
    // 1500 millicores needs two allowed CPUs to mean anything; 500
    // proves a fraction never reports zero or two. The pinned cases
    // run only where the runtime reports `cpuset`: a cgroup that
    // delegates only memory/cpu/pids (dagrun's per-step scope, #28
    // delegated-cpuset) makes farmd rightly refuse an opted-in
    // profile by name, and `limits_error` is not relaxed to suit
    // the gate. The fake-CLI tests prove that refusal and the
    // no-cpuset default; here the default case and everything
    // after it run either way, so a missing controller costs only
    // the pinned proof, never the custody and negative cases.
    if host_nproc().is_some() {
        let pool = farmd::cpuset::allowed().unwrap().len();
        let mut cases = vec![if pool >= 2 {
            ("nproc", 1500u64, 2usize)
        } else {
            ("nproc", 500, 1)
        }];
        let controllers = podman_controllers(&storage);
        if controllers.iter().any(|c| c == "cpuset") {
            cases.push(("nproc-pinned", 500, 1));
            if pool >= 2 {
                cases.push(("nproc-pinned", 1500, 2));
            } else {
                eprintln!("SKIP container nproc-pinned 1500: only {pool} allowed CPU");
            }
        } else {
            eprintln!(
                "SKIP container nproc-pinned 500/1500: runtime-controllers-missing: \
                 podman cgroup controllers {controllers:?} lack [\"cpuset\"]"
            );
        }
        for (prof, milli, width) in cases {
            // CPU is the subject, so memory isn't tightened around
            // whatever the host's nproc happens to be: a standalone
            // GNU binary here, a multicall Rust coreutils on the
            // hosted runner, and 64 MiB was never a claim this case
            // meant to make about either one.
            let id =
                farm.submit_milli_memory(&format!("{prof}{milli}"), prof, 60, milli, 256 << 20);
            let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
            assert_eq!(
                s["job"]["state"],
                "succeeded",
                "{prof} {milli}: {s} {}",
                farm.job_evidence(&id, &s)
            );
            let text = farm.out_text(&id, &s);
            println!("MEASURED container {prof} {milli} millicores: {text:?}");
            let field = |k: &str| {
                text.lines()
                    .find_map(|l| l.strip_prefix(k))
                    .unwrap_or_else(|| panic!("{k} missing in {text:?}"))
                    .trim()
                    .to_string()
            };
            for k in [
                "OMP_NUM_THREADS=",
                "RAYON_NUM_THREADS=",
                "TOKIO_WORKER_THREADS=",
                "CARGO_BUILD_JOBS=",
            ] {
                assert_eq!(field(k), width.to_string(), "{prof} {milli} {k}: {text}");
            }
            assert_eq!(
                field("MAKEFLAGS="),
                format!("-j{width}"),
                "{prof} {milli}: {text}"
            );
            // The worker ran under a credential-bearing proxy env
            // (see spawn_worker); a networkless job sees none of it
            // and no copied host /etc/hosts (the scratch image
            // carries none of its own).
            assert_eq!(field("proxy="), "unset", "{prof} {milli}: {text}");
            assert_eq!(field("hosts="), "0", "{prof} {milli}: {text}");
            if prof == "nproc-pinned" {
                assert_eq!(field("nproc="), width.to_string(), "{milli}: {text}");
                let set = farmd::cpuset::parse(&field("cpuset.cpus.effective="))
                    .unwrap_or_else(|| panic!("cpuset in {text:?}"));
                assert_eq!(set.len(), width, "{milli}: {text}");
            }
            let quota: Vec<u64> = field("cpu.max=")
                .split_whitespace()
                .map(|v| v.parse().unwrap_or_else(|_| panic!("cpu.max in {text:?}")))
                .collect();
            assert_eq!(
                quota[0] * 1000,
                milli * quota[1],
                "{milli}: quota beside the set: {text}"
            );
        }
        assert_eq!(containers_left(&storage), "");
    } else {
        eprintln!("SKIP container nproc: no nproc on PATH");
    }

    // An absent image and an absent runtime are both known before a
    // claim now, so their jobs queue unclaimed with no attempt spent
    // rather than burning a could-not-run each; the cached
    // image-absent / runtime-absent error stays worker-local, and
    // the server names the cold profile. Jobs behind them still run,
    // which the oci-runner proves: it has no image question, so it
    // claims and refuses in preflight by its own name as before.
    let mut cold = vec![];
    for key in ["missing", "absent"] {
        cold.push((key, farm.submit(key, key, 60)));
    }
    let id = farm.submit("ocirunner", "ocirunner", 60);
    let s = farm.wait_state(&id, &["could_not_run", "succeeded", "failed"]);
    assert_eq!(s["job"]["state"], "could_not_run", "ocirunner: {s}");
    assert!(
        s.to_string().contains("oci-runner-unenforced-limits"),
        "ocirunner: {s}"
    );
    for (key, id) in cold {
        let s = farm.call("status", json!({"job_id": id}));
        assert_eq!(s["job"]["state"], "queued", "{key}: {s}");
        assert_eq!(
            s["job"]["attempts"],
            json!([]),
            "{key} spent an attempt: {s}"
        );
        assert!(
            s["explain"]
                .as_str()
                .unwrap_or("")
                .contains(&format!("image not ready for profile {key}")),
            "{key}: {s}"
        );
    }

    // Timeout and cancel each remove the recorded container.
    let id = farm.submit("timeout", "long", 3);
    let s = farm.wait_state(&id, &["failed"]);
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("timeout"),
        "{s}"
    );
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("gone: true"),
        "{s}"
    );
    assert_eq!(containers_left(&storage), "");

    let id = farm.submit("cancel", "long", 600);
    wait_until("long container started", || {
        let attempts = farm.dir.join("w1-state/attempts");
        std::fs::read_dir(attempts)
            .ok()?
            .flatten()
            .any(|e| {
                e.path().join("work/started").exists()
                    && e.file_name().to_string_lossy().starts_with(&id)
            })
            .then_some(())
    });
    farm.call("cancel", json!({"job_id": id}));
    let s = farm.wait_state(&id, &["aborted"]);
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("recorded container"),
        "{s}"
    );
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("gone: true"),
        "{s}"
    );
    assert_eq!(containers_left(&storage), "");
    println!("podman proof image {image} output {text:?}");
}

/// A fake runtime CLI recording every argv: the contract farmd speaks,
/// not evidence about Docker or Podman. `mode` picks the lie it tells.
fn fake_docker(dir: &Path, name: &str, rootless: bool, image: &str) -> (PathBuf, PathBuf) {
    fake_cli(dir, name, if rootless { "ok" } else { "rootful" }, image)
}
fn fake_cli(dir: &Path, name: &str, mode: &str, image: &str) -> (PathBuf, PathBuf) {
    let log = dir.join(format!("{name}.log"));
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time
a, mode = sys.argv[1:], {mode:?}
open({log:?}, "a").write(json.dumps(a) + "\n")
e = {{k: os.environ.get(k) for k in (
    "DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG", "CONTAINER_HOST",
    "CONTAINER_CONNECTION", "CONTAINERS_CONF", "CONTAINERS_CONF_OVERRIDE",
    "CONTAINERS_STORAGE_CONF", "PODMAN_CONNECTIONS_CONF",
    "FARMD_DELEGATED_CGROUP", "DAGRUN_DELEGATED_CGROUP")}}
o = os.environ.get("CONTAINERS_CONF_OVERRIDE")
e["CONTAINERS_CONF_OVERRIDE_CONTENT"] = open(o).read() if o else None
open({log:?} + ".env", "a").write(json.dumps(e) + "\n")
while a[:1] in (["--root"], ["--runroot"]): a = a[2:]
if a == ["run", "--help"]:
    print('      --cgroups string   ("enabled"|"disabled"' + ("" if mode == "podman-no-split" else '|"split"') + ")")
    sys.exit(0)
if mode == "daemon-down" and a[:1] in (["rm"], ["container"], ["stop"], ["kill"]):
    print("Cannot connect to the Docker daemon", file=sys.stderr); sys.exit(1)
if a[:1] == ["info"] and mode.startswith("podman"):
    print(json.dumps({{"version": {{"Version": "0-fake"}},
        "host": {{"arch": "amd64", "cgroupVersion": "v2",
                 "cgroupControllers": [] if "no-controllers" in mode else ([] if mode == "podman-no-cpuset" else ["cpuset"]) + ["cpu", "memory"] + ([] if mode == "podman-no-pids" else ["pids"]),
                 "security": {{"rootless": True}}}},
        "store": {{"graphRoot": "/fake", "graphDriverName": "overlay"}}}}))
elif a[:1] == ["info"]:
    if mode == "helper":  # exits, leaving a helper holding stdout
        subprocess.Popen([sys.executable, "-c", "import time; time.sleep(8)"])
    opts = {{"rootful": [], "seccomp": ["name=seccomp,profile=rootless-hardened"]}}.get(mode, ["name=rootless"])
    print(json.dumps({{"ServerVersion": "0-fake", "Architecture": "x86_64",
        "DockerRootDir": "/fake", "Driver": "overlay2",
        "CgroupVersion": "1" if mode == "v1" else "2",
        "SecurityOptions": opts}}))
elif a[:2] == ["image", "inspect"]:
    if os.path.exists({log:?} + ".image-absent"):
        # "hold" keeps the answer back until the test releases it,
        # so a background probe arriving first can't turn the cache
        # cold before the job the test means to claim has claimed.
        # The caller's own bound kills this if nobody releases it.
        if open({log:?} + ".image-absent").read().strip() == "hold":
            while not os.path.exists({log:?} + ".image-absent.release"):
                time.sleep(0.025)
        print("Error: No such image: " + a[2], file=sys.stderr); sys.exit(1)
    print(json.dumps([{{"Id": "sha256:" + "b"*64,
        "Architecture": "" if mode == "empty-arch" else "amd64", "Os": "linux",
        "Digest": "sha256:" + "a"*64,
        "Config": {{"Volumes": {{"/data": {{}}}}}} if mode == "volumes" else {{}},
        "Size": 123, "RepoDigests": [{image:?}]}}]))
elif a[:1] == ["run"]:
    cid = a[a.index("--cidfile") + 1]
    open(cid, "w").write("c" * 64)
    work = [x for x in a if x.endswith(":/work:rw")][0][:-len(":/work:rw")]
    open(work + "/out.txt", "w").write("fake docker\n")
    print("fake-log", flush=True)
    if "slow" in mode:
        import time; time.sleep(120)
elif a[:2] == ["container", "inspect"]:
    print('Error: No such container: ' + a[2], file=sys.stderr); sys.exit(1)
"#,
        log = log.to_string_lossy(),
        mode = mode,
        image = image
    );
    let p = dir.join(name);
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    (p, log)
}
fn calls(log: &Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The file that makes a fake runtime's inspect answer absent.
fn image_absent_toggle(log: &Path) -> PathBuf {
    PathBuf::from(format!("{}.image-absent", log.display()))
}

#[cfg(target_os = "linux")]
#[test]
fn ungoverned_container_pause_refusal_releases_the_only_slot() {
    if std::env::consts::ARCH != "x86_64" {
        return; // The fake image is amd64.
    }
    let mut farm = Farm::new("pause-custody-refusal");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_docker(&farm.dir, "docker", true, &image);
    let profiles = json!({
        "boxed": profile(vec!["/guest".into()], json!({"kind":"docker","image":image,"binary":bin}))
    });
    let config = farm.config(profiles);
    let mut worker: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    worker["slots"] = json!(1);
    // A configured presence source requires owned cgroup custody.
    worker["presence_files"] = json!([farm.dir.join("presence.json")]);
    std::fs::write(&config, worker.to_string()).unwrap();
    farm.workers.push(farm.spawn_worker(&config, None));
    let refused = |id: &str| {
        wait_until("container refused before spawn", || {
            let status = farm.call("status", json!({"job_id":id}));
            status["job"]["attempts"]
                .as_array()?
                .iter()
                .any(|attempt| {
                    attempt["outcome"] == "refused"
                        && attempt["reason"] == "owner pause requires a delegated attempt cgroup"
                })
                .then_some(())
        });
    };
    let first = farm.submit("first", "boxed", 60);
    refused(&first);
    farm.call("cancel", json!({"job_id":first}));
    let second = farm.submit("second", "boxed", 60);
    refused(&second);
    assert!(!calls(&log)
        .iter()
        .any(|argv| argv.first().is_some_and(|arg| arg == "run")
            && argv.get(1).is_none_or(|arg| arg != "--help")));
}

#[test]
fn docker_fake_cli_contract_and_doctor() {
    // amd64 fake; on another arch the preflight rightly refuses.
    if std::env::consts::ARCH != "x86_64" {
        eprintln!("SKIP fake docker: arch {}", std::env::consts::ARCH);
        return;
    }
    let mut farm = Farm::new("docker");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_docker(&farm.dir, "docker", true, &image);
    let (rootful, _) = fake_docker(&farm.dir, "docker-rootful", false, &image);
    let profiles = json!({
        "boxed": profile(vec!["/guest".into(), "{work}".into(), "{checkout}".into()],
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy(), "pids": 64})),
        "pinned": pinned(profile(vec!["/guest".into()],
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy(), "pids": 64}))),
        "rootful": profile(vec!["/guest".into()],
            json!({"kind": "docker", "image": image, "binary": rootful.to_string_lossy()})),
        "plain": profile(vec!["/bin/true".into()], json!({"kind": "host"})),
    });
    // Doctor before any worker: discovery, named gaps, no container.
    let cfg = farm.config(profiles.clone());
    let mut c = Command::new(BIN);
    c.args(["doctor", "--config"]).arg(&cfg);
    let out = clean_env(&mut c).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    // A rootful profile in the report means jobs cannot all run.
    assert!(!out.status.success(), "{text}");
    for want in [
        "executor docker",
        "rootless=true",
        "storage=/fake",
        "unproven live",
        "runtime-rootful",
        "present",
        "executor host",
        "never pulls",
    ] {
        assert!(text.contains(want), "doctor missing {want:?}:\n{text}");
    }
    farm.worker(profiles);
    let id = farm.submit_milli("boxed", "boxed", 60, 1500);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let seen: Vec<Vec<String>> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let run = seen.iter().find(|c| c[0] == "run").expect("run call");
    let joined = run.join(" ");
    for want in [
        "--pull=never",
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "no-new-privileges",
        "--cpus=1.500",
        "--memory=67108864",
        "--memory-swap=67108864",
        "--user=0:0",
        "--pids-limit=64",
        ":/work:rw",
        ":/checkout:ro",
        "--entrypoint /guest",
        "/work /checkout",
    ] {
        assert!(joined.contains(want), "run argv missing {want:?}: {joined}");
    }
    // Default off: no set at all beside the quota, and the thread
    // caps at ceil(1500/1000) instead.
    assert!(
        !joined.contains("--cpuset-cpus"),
        "default pinned: {joined}"
    );
    // Podman's flags are not Docker's.
    assert!(
        !joined.contains("--http-proxy") && !joined.contains("--no-hosts"),
        "{joined}"
    );
    for want in [
        "--env OMP_NUM_THREADS=2",
        "--env OPENBLAS_NUM_THREADS=2",
        "--env MKL_NUM_THREADS=2",
        "--env RAYON_NUM_THREADS=2",
        "--env TOKIO_WORKER_THREADS=2",
        "--env CARGO_BUILD_JOBS=2",
        "--env RUST_TEST_THREADS=2",
        "--env CMAKE_BUILD_PARALLEL_LEVEL=2",
        "--env GOMAXPROCS=2",
        "--env MAKEFLAGS=-j2",
    ] {
        assert!(joined.contains(want), "run argv missing {want:?}: {joined}");
    }
    for banned in [
        "sock",
        "--privileged",
        "token",
        "--network=host",
        "--pid=host",
    ] {
        assert!(
            !joined.contains(banned),
            "run argv carries {banned:?}: {joined}"
        );
    }
    assert!(
        seen.iter()
            .any(|c| c[0] == "rm" && c.contains(&"-v".to_string()) && c.contains(&"c".repeat(64))),
        "recorded ID never removed: {seen:?}"
    );
    // Opted in: the set beside the same quota and caps,
    // ceil(1500/1000) CPUs or the whole allowed pool on a one-CPU host.
    let id = farm.submit_milli("pinned", "pinned", 60, 1500);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let runs: Vec<Vec<String>> = calls(&log).into_iter().filter(|c| c[0] == "run").collect();
    assert_eq!(runs.len(), 2, "{runs:?}");
    let joined = runs[1].join(" ");
    let set = runs[1]
        .iter()
        .find_map(|a| a.strip_prefix("--cpuset-cpus="))
        .unwrap_or_else(|| panic!("no --cpuset-cpus in {joined}"));
    assert_eq!(
        farmd::cpuset::parse(set).unwrap().len(),
        2.min(farmd::cpuset::allowed().unwrap().len()),
        "{joined}"
    );
    assert!(
        joined.contains("--cpus=1.500") && joined.contains("--env MAKEFLAGS=-j2"),
        "{joined}"
    );
    let id = farm.submit("rootful", "rootful", 60);
    let s = farm.wait_state(&id, &["could_not_run", "succeeded"]);
    assert_eq!(s["job"]["state"], "could_not_run", "{s}");
    assert!(s.to_string().contains("runtime-rootful"), "{s}");
}

#[test]
fn container_config_refusals() {
    let farm = Farm::new("config");
    let d = "a".repeat(64);
    for (name, ex, argv, why) in [
        (
            "tag",
            json!({"kind": "podman", "image": "localhost/x:latest"}),
            "/g",
            "image-not-digest-pinned",
        ),
        (
            "tagdigest",
            json!({"kind": "podman", "image": format!("localhost/x:v1@sha256:{d}")}),
            "/g",
            "image-not-digest-pinned",
        ),
        (
            "relative",
            json!({"kind": "podman", "image": format!("localhost/x@sha256:{d}")}),
            "guest",
            "absolute",
        ),
        (
            "ocinobin",
            json!({"kind": "oci-runner", "image": format!("localhost/x@sha256:{d}")}),
            "/g",
            "explicit binary",
        ),
        (
            "dockerstore",
            json!({"kind": "docker", "image": format!("localhost/x@sha256:{d}"), "storage_root": "/x"}),
            "/g",
            "podman only",
        ),
        ("unknown", json!({"kind": "vm"}), "/g", "unknown executor"),
        (
            "hostimage",
            json!({"kind": "host", "image": format!("localhost/x@sha256:{d}")}),
            "/g",
            "no image",
        ),
        (
            "pids",
            json!({"kind": "podman", "image": format!("localhost/x@sha256:{d}"), "pids": 0}),
            "/g",
            "pids 0",
        ),
    ] {
        let f = farm.config(json!({"p": profile(vec![argv.into()], ex)}));
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(e.contains(why), "{name}: {e} want {why}");
    }
    // The old config shape (no executor) still loads as host, and
    // a cpuset nobody asked for is off.
    let f = farm.config(json!({"p": {"argv": ["/bin/true"], "classes": ["ci"]}}));
    let cfg = farmd::worker::load_config(&f).unwrap();
    assert_eq!(cfg.profiles["p"].executor.kind, "host");
    assert!(!cfg.profiles["p"].cpuset && !cfg.cpuset_wanted());
    // An opt-in nothing can honour refuses the config by name; a
    // container opt-in loads.
    for (name, p) in [
        (
            "ungoverned host",
            json!({"argv": ["/bin/true"], "classes": ["ci"], "cpuset": true}),
        ),
        (
            "oci-runner",
            pinned(profile(
                vec!["/g".into()],
                json!({"kind": "oci-runner", "image": format!("localhost/x@sha256:{d}"),
                       "binary": "/bin/true"}),
            )),
        ),
    ] {
        let f = farm.config(json!({"p": p}));
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(e.contains("cpuset-unenforceable"), "{name}: {e}");
    }
    let f = farm.config(json!({"p": pinned(profile(vec!["/g".into()],
        json!({"kind": "podman", "image": format!("localhost/x@sha256:{d}")})))}));
    let cfg = farmd::worker::load_config(&f).unwrap();
    assert!(cfg.profiles["p"].cpuset && cfg.cpuset_wanted());

    // Devices (#3066 farmd-device-profiles): default empty, the one
    // probed shape loads, every other shape refuses by name.
    let image = format!("localhost/x@sha256:{d}");
    let dev = |kind: &str, devices: Value| {
        profile(
            vec!["/g".into()],
            json!({"kind": kind, "image": image, "binary": "/bin/true", "devices": devices}),
        )
    };
    let kvm = json!([{"path": "/dev/kvm", "access": "rw"}]);
    let edit = |f: &Path, g: &dyn Fn(&mut Value)| {
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
        g(&mut v);
        std::fs::write(f, v.to_string()).unwrap();
    };
    // Named trusted submitters are required, not advised: absent and
    // explicitly empty (any authenticated submitter) both refuse.
    let f = farm.config(json!({"p": dev("podman", kvm.clone())}));
    for submitters in [None, Some(json!([]))] {
        if let Some(s) = submitters {
            edit(&f, &|v| v["allowed_submitters"] = s.clone());
        }
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(
            e.starts_with("device-trusted-submitters-required: profile p"),
            "{e}"
        );
    }
    edit(&f, &|v| v["allowed_submitters"] = json!(["me"]));
    let cfg = farmd::worker::load_config(&f).unwrap();
    assert_eq!(cfg.profiles["p"].executor.devices.len(), 1);
    let f = farm.config(json!({"p": profile(vec!["/g".into()], json!({"kind":"podman","image":image,"binary":"/bin/true","seccomp":"unconfined"}))}));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(
        e.starts_with("seccomp-trusted-submitters-required: profile p"),
        "{e}"
    );
    edit(&f, &|v| v["allowed_submitters"] = json!(["me"]));
    assert_eq!(
        farmd::worker::load_config(&f).unwrap().profiles["p"]
            .executor
            .seccomp,
        "unconfined"
    );
    // Unmasked /proc keeps its own names: trusted submitters at
    // load, and the real network where the executor alone can't see
    // it.
    let f = farm.config(json!({"p": profile(vec!["/g".into()], json!({"kind":"podman","image":image,"binary":"/bin/true","unmask_proc":true}))}));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(
        e.starts_with("unmask-trusted-submitters-required: profile p"),
        "{e}"
    );
    edit(&f, &|v| v["allowed_submitters"] = json!(["me"]));
    assert!(
        farmd::worker::load_config(&f).unwrap().profiles["p"]
            .executor
            .unmask_proc
    );
    edit(&f, &|v| v["profiles"]["p"]["network"] = json!("egress"));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(e.starts_with("unmask-network-unproven"), "{e}");
    let f = farm.config(json!({"p": profile(vec!["/g".into()], json!({"kind":"podman","image":image,"binary":"/bin/true","systempaths_unconfined":true}))}));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(
        e.starts_with("systempaths-trusted-submitters-required: profile p"),
        "{e}"
    );
    edit(&f, &|v| v["allowed_submitters"] = json!(["me"]));
    assert!(
        farmd::worker::load_config(&f).unwrap().profiles["p"]
            .executor
            .systempaths_unconfined
    );
    edit(&f, &|v| v["profiles"]["p"]["network"] = json!("egress"));
    assert!(farmd::worker::load_config(&f)
        .unwrap_err()
        .starts_with("systempaths-network-unproven"));
    // The one term the siblings don't share refuses at load too, by
    // its own name under bad-config, before any governor check.
    let f = farm.config(json!({"p": profile(vec!["/g".into()], json!({"kind":"podman","image":image,"binary":"/bin/true","systempaths_unconfined":true,"identity":{"uid":0,"gid":0}}))}));
    edit(&f, &|v| v["allowed_submitters"] = json!(["me"]));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(e.contains("systempaths-identity-unproven"), "{e}");
    // A delegated cgroup keeps its own names at load too, even
    // though a valid one always names seccomp and systempaths beside
    // it: the combination, the governor, and trusted submitters each
    // refuse as delegation rather than as a sibling grant.
    let delegated = |extra: Value| {
        let mut ex = json!({"kind": "podman", "image": image, "binary": "/bin/true",
            "pids": 128, "delegated_cgroup": true, "seccomp": "unconfined",
            "systempaths_unconfined": true});
        for (k, v) in extra.as_object().unwrap() {
            ex[k] = v.clone();
        }
        farm.config(json!({"p": profile(vec!["/g".into()], ex)}))
    };
    let f = delegated(json!({"systempaths_unconfined": false}));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(e.contains("delegated-cgroup-combination-unproven"), "{e}");
    let f = delegated(json!({}));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(e.starts_with("delegated-cgroup-ungoverned-unproven"), "{e}");
    edit(&f, &|v| {
        v["governor"] = json!({"profile": "devserver", "disk_quota": "ext4-image"})
    });
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(
        e.starts_with("delegated-cgroup-trusted-submitters-required: profile p"),
        "{e}"
    );
    edit(&f, &|v| v["allowed_submitters"] = json!(["me"]));
    assert!(
        farmd::worker::load_config(&f).unwrap().profiles["p"]
            .executor
            .delegated_cgroup
    );
    edit(&f, &|v| v["profiles"]["p"]["network"] = json!("egress"));
    let e = farmd::worker::load_config(&f).unwrap_err();
    // Egress breaks the seccomp grant delegation rides on, and that
    // shared check speaks first at load; the shape test pins
    // delegation's own network name where the function is judged.
    assert!(e.starts_with("seccomp-network-unproven"), "{e}");
    for (name, p, why) in [
        (
            "unlisted",
            dev("podman", json!([{"path": "/dev/mem", "access": "rw"}])),
            "device-not-allowlisted",
        ),
        (
            "wildcard",
            dev("podman", json!([{"path": "/dev/*", "access": "rw"}])),
            "device-not-allowlisted",
        ),
        (
            "relative",
            dev("podman", json!([{"path": "dev/kvm", "access": "rw"}])),
            "device-not-allowlisted",
        ),
        (
            "mknod access",
            dev("podman", json!([{"path": "/dev/kvm", "access": "rwm"}])),
            "device-access-refused",
        ),
        (
            "duplicate",
            dev(
                "podman",
                json!([{"path": "/dev/kvm", "access": "rw"}, {"path": "/dev/kvm", "access": "rw"}]),
            ),
            "device-duplicate",
        ),
        (
            "docker",
            dev("docker", kvm.clone()),
            "device-executor-unproven",
        ),
        (
            "oci-runner",
            dev("oci-runner", kvm.clone()),
            "device-executor-unproven",
        ),
        (
            "host",
            profile(
                vec!["/bin/true".into()],
                json!({"kind": "host", "devices": kvm.clone()}),
            ),
            "device-executor-unproven",
        ),
        (
            "privileged",
            profile(
                vec!["/g".into()],
                json!({"kind": "podman", "image": image, "privileged": true}),
            ),
            "privileged",
        ),
    ] {
        let f = farm.config(json!({"p": p}));
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(e.contains(why), "{name}: {e} want {why}");
    }
    // Cross-field shapes: network, governor, a typed label, and no
    // label room for the generated one. Each keeps its own name even
    // with no trusted submitters named.
    for (name, g, why) in [
        (
            "egress",
            (|v: &mut Value| v["profiles"]["p"]["network"] = json!("egress")) as fn(&mut Value),
            "device-network-unproven",
        ),
        (
            "host network",
            |v| v["profiles"]["p"]["network"] = json!("host"),
            "device-network-unproven",
        ),
        (
            "governed",
            |v| v["governor"] = json!({"profile": "devserver"}),
            "device-governed-unproven",
        ),
        (
            "typed label",
            |v| v["labels"] = json!(["dev-kvm"]),
            "device-label-typed",
        ),
        (
            "64 labels",
            |v| v["labels"] = json!((0..64).map(|i| format!("l{i}")).collect::<Vec<_>>()),
            "device-label-room",
        ),
    ] {
        let f = farm.config(json!({"p": dev("podman", kvm.clone())}));
        edit(&f, &g);
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(e.contains(why), "{name}: {e} want {why}");
    }

    // Empty mounts (#3112 farmd-executor-idmap): default empty, the
    // one allowlisted path loads on Podman, and every other spelling
    // or executor refuses by name. The mount carries no host bytes
    // and no device, so the network, the governor, and an empty
    // allowed_submitters don't narrow it the way they narrow a device
    // or an identity.
    let mount = |kind: &str, mounts: Value| {
        profile(
            vec!["/g".into()],
            json!({"kind": kind, "image": image, "binary": "/bin/true", "pids": 128,
                   "empty_mounts": mounts}),
        )
    };
    let f = farm.config(json!({"p": mount("podman", json!(["/test"]))}));
    let cfg = farmd::worker::load_config(&f).unwrap();
    assert_eq!(cfg.profiles["p"].executor.empty_mounts, ["/test"]);
    assert!(
        cfg.allowed_submitters.is_empty(),
        "no submitter rule rode along"
    );
    for (name, g) in [
        (
            "egress",
            (|v: &mut Value| v["profiles"]["p"]["network"] = json!("egress")) as fn(&mut Value),
        ),
        ("host network", |v| {
            v["profiles"]["p"]["network"] = json!("host")
        }),
        (
            "governed",
            |v| v["governor"] = json!({"profile": "devserver", "disk_quota": "ext4-image"}),
        ),
        ("explicitly empty", |v| {
            v["profiles"]["p"]["executor"]["empty_mounts"] = json!([])
        }),
    ] {
        let f = farm.config(json!({"p": mount("podman", json!(["/test"]))}));
        edit(&f, &g);
        farmd::worker::load_config(&f).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    for (name, p, why) in [
        (
            "system tree",
            mount("podman", json!(["/etc"])),
            "empty-mount-not-allowlisted",
        ),
        (
            "farmd mount",
            mount("podman", json!(["/work"])),
            "empty-mount-not-allowlisted",
        ),
        (
            "nested",
            mount("podman", json!(["/test/nested"])),
            "empty-mount-not-allowlisted",
        ),
        (
            "trailing slash",
            mount("podman", json!(["/test/"])),
            "empty-mount-not-allowlisted",
        ),
        (
            "persistent results",
            mount("podman", json!(["/results"])),
            "empty-mount-not-allowlisted",
        ),
        (
            "duplicate",
            mount("podman", json!(["/test", "/test"])),
            "empty-mount-duplicate",
        ),
        (
            "too many",
            mount("podman", json!(vec!["/test"; 5])),
            "empty-mount-too-many",
        ),
        (
            "docker",
            mount("docker", json!(["/test"])),
            "empty-mount-executor-unproven",
        ),
        (
            "oci-runner",
            mount("oci-runner", json!(["/test"])),
            "empty-mount-executor-unproven",
        ),
        (
            "host",
            profile(
                vec!["/bin/true".into()],
                json!({"kind": "host", "empty_mounts": ["/test"]}),
            ),
            "empty-mount-executor-unproven",
        ),
        (
            "options",
            profile(
                vec!["/g".into()],
                json!({"kind": "podman", "image": image, "tmpfs": ["/test"]}),
            ),
            "tmpfs",
        ),
    ] {
        let f = farm.config(json!({"p": p}));
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(e.contains(why), "{name}: {e} want {why}");
    }
}

fn amd64() -> bool {
    if std::env::consts::ARCH != "x86_64" {
        eprintln!("SKIP fake runtime: arch {}", std::env::consts::ARCH);
        return false;
    }
    true
}

#[test]
fn volumes_rootless_substring_and_weak_cgroups_refuse_before_run() {
    if !amd64() {
        return;
    }
    let mut farm = Farm::new("refusals");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let mut profiles = json!({});
    let mut logs = vec![];
    for (name, kind) in [
        ("volumes", "docker"),
        ("seccomp", "docker"),
        ("v1", "docker"),
        ("empty-arch", "docker"),
        ("podman-no-pids", "podman"),
        ("podman-no-cpuset", "podman"),
    ] {
        let (bin, log) = fake_cli(&farm.dir, name, name, &image);
        logs.push(log);
        let p = profile(
            vec!["/guest".into()],
            json!({"kind": kind, "image": image, "binary": bin.to_string_lossy()}),
        );
        // The no-cpuset runtime carries both shapes: only the
        // profile that asked for a set may refuse over it.
        if name == "podman-no-cpuset" {
            profiles["podman-no-cpuset-default"] = p.clone();
            profiles[name] = pinned(p);
        } else {
            profiles[name] = p;
        }
    }
    farm.worker(profiles);
    // The image verdicts (image-volumes, image-arch-mismatch) are
    // known before a claim, so those jobs queue unclaimed below.
    // Rootless state and controllers stay in the full preflight on
    // purpose, so a runtime with a warm image still refuses each job
    // by name rather than reading as a cold store.
    let mut cold = vec![];
    for key in ["volumes", "empty-arch"] {
        cold.push((key, farm.submit(key, key, 60)));
    }
    for (key, why) in [
        ("seccomp", "runtime-rootful"),
        ("v1", "runtime-cgroup-unsupported"),
        ("podman-no-pids", "runtime-controllers-missing"),
        ("podman-no-cpuset", "runtime-controllers-missing"),
    ] {
        let id = farm.submit(key, key, 60);
        let s = farm.wait_state(&id, &["could_not_run", "succeeded", "failed"]);
        assert_eq!(s["job"]["state"], "could_not_run", "{key}: {s}");
        assert!(s.to_string().contains(why), "{key} want {why}: {s}");
    }
    for (key, id) in cold {
        let s = farm.call("status", json!({"job_id": id}));
        assert_eq!(s["job"]["state"], "queued", "{key}: {s}");
        assert_eq!(
            s["job"]["attempts"],
            json!([]),
            "{key} spent an attempt: {s}"
        );
        assert!(
            s["explain"]
                .as_str()
                .unwrap_or("")
                .contains(&format!("image not ready for profile {key}")),
            "{key}: {s}"
        );
    }
    for log in &logs {
        assert!(
            calls(log).iter().all(|c| c[0] != "run"),
            "refused runtime ran a container: {log:?} {:?}",
            calls(log)
        );
    }
    // Same runtime, no opt-in: the quota needs no cpuset controller,
    // so the job runs, unpinned, with its thread caps.
    let id = farm.submit_milli("no-cpuset-default", "podman-no-cpuset-default", 60, 500);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let run = calls(logs.last().unwrap())
        .into_iter()
        .find(|c| c[0] == "run")
        .expect("default job never ran")
        .join(" ");
    assert!(
        run.contains("--cpus=0.500")
            && !run.contains("--cpuset-cpus")
            && run.contains("--env OMP_NUM_THREADS=1")
            && run.contains("--env MAKEFLAGS=-j1")
            && run.contains("--http-proxy=false")
            && run.contains("--no-hosts"),
        "{run}"
    );
}

#[test]
fn cold_image_queues_without_an_attempt_and_stale_warm_corrects() {
    if !amd64() {
        return;
    }
    // One slot for the cold and stale farms, so work behind a cold
    // job succeeding is the proof the worker polled and skipped it,
    // not a sleep. The race at the end needs two.
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let profiles = |bin: &Path| {
        json!({
            "boxed": profile(vec!["/guest".into()],
                json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy()})),
            "plain": profile(vec!["/bin/sh".into(), "-c".into(), "echo ok > {work}/out.txt".into()],
                json!({"kind": "host"})),
        })
    };
    let one_slot = |farm: &mut Farm, profiles: Value| {
        let cfg = farm.config(profiles);
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        v["slots"] = json!(1);
        std::fs::write(&cfg, v.to_string()).unwrap();
        let c = farm.spawn_worker(&cfg, None);
        farm.workers.push(c);
    };
    let queued_cold = |farm: &Farm, id: &str| {
        let s = farm.call("status", json!({"job_id": id}));
        assert_eq!(s["job"]["state"], "queued", "{s}");
        assert_eq!(
            s["job"]["attempts"],
            json!([]),
            "a cold claim spent an attempt: {s}"
        );
        assert!(
            s["explain"]
                .as_str()
                .unwrap_or("")
                .contains("image not ready for profile boxed"),
            "{s}"
        );
    };
    let inspected = |log: &Path| {
        calls(log)
            .iter()
            .any(|c| c.first().map(String::as_str) == Some("image"))
    };
    // The phase turns running inside the image gate, just before
    // preflight, so progress is what proves a job is past its cache
    // recheck and holding the gate. State alone wouldn't: a claimed
    // job is running server-side from the grant, and a background
    // round released at the same moment could turn the cache cold
    // before the job rechecked it.
    let planning = |farm: &Farm, ids: &[&str]| {
        wait_until("a job planning", || {
            ids.iter()
                .any(|id| {
                    farm.call("status", json!({ "job_id": id }))["job"]["progress"] == "running"
                })
                .then_some(())
        })
    };

    // Cold from the first probe. The worker registers with the cold
    // profile advertised and claiming, so the submit below is
    // judged against that record: the job queues where a
    // no-worker-can-fit would have refused it.
    let mut farm = Farm::new("cold-image");
    let (bin, log) = fake_cli(&farm.dir, "docker", "ok", &image);
    std::fs::write(image_absent_toggle(&log), "").unwrap();
    one_slot(&mut farm, profiles(&bin));
    wait_until("cold profile advertised", || {
        let q = farm.call("queue", json!({}));
        let ad = &q["workers"][0]["ad"];
        (inspected(&log)
            && ad["can_claim"] == true
            && ad["profiles"].as_array().is_some_and(|ps| {
                ps.iter()
                    .any(|p| p["name"] == "boxed" && p["image_ready"] == false)
            }))
        .then_some(())
    });
    // max_attempts is 1 in the submit helper: one burned claim
    // would finish this job, which is the failure readiness exists
    // to stop.
    let cold = farm.submit("cold", "boxed", 60);
    let behind = farm.submit("behind", "plain", 60);
    let s = farm.wait_state(&behind, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "host work behind cold: {s}");
    queued_cold(&farm, &cold);
    assert!(
        calls(&log).iter().all(|c| c[0] != "run" && c[0] != "pull"),
        "a cold image ran or pulled: {:?}",
        calls(&log)
    );
    drop(farm);

    // Stale warm. The image leaves after a job ran on it, so the
    // cache still says warm and the next job claims; its own
    // preflight is what finds out, and that correction is what
    // keeps the job after it queued. The fake holds its absent
    // answer until the job is planning, because a background round
    // landing first would otherwise be a race on the minute's
    // cadence rather than the stale path this means to prove.
    let mut farm = Farm::new("stale-image");
    let (bin, log) = fake_cli(&farm.dir, "docker", "ok", &image);
    one_slot(&mut farm, profiles(&bin));
    let id = farm.submit("warm", "boxed", 60);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "warm first: {s}");
    let toggle = image_absent_toggle(&log);
    std::fs::write(&toggle, "hold").unwrap();
    let second = farm.submit("stale", "boxed", 60);
    planning(&farm, &[&second]);
    std::fs::write(PathBuf::from(format!("{}.release", toggle.display())), "").unwrap();
    let s = farm.wait_state(&second, &["could_not_run", "succeeded", "failed"]);
    assert_eq!(s["job"]["state"], "could_not_run", "{s}");
    assert!(s.to_string().contains("image-absent"), "{s}");
    assert_eq!(s["job"]["attempts"].as_array().unwrap().len(), 1, "{s}");
    // Corrected, so the next boxed job doesn't claim at all. A
    // background round after the release agrees the image is gone,
    // so this doesn't depend on where the cadence falls either.
    let third = farm.submit("after", "boxed", 60);
    let behind = farm.submit("behind", "plain", 60);
    let s = farm.wait_state(&behind, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "host work behind cold: {s}");
    queued_cold(&farm, &third);
    assert_eq!(
        calls(&log).iter().filter(|c| c[0] == "run").count(),
        1,
        "only the warm job ran: {:?}",
        calls(&log)
    );
    assert!(
        calls(&log).iter().all(|c| c[0] != "pull"),
        "readiness pulled: {:?}",
        calls(&log)
    );
    drop(farm);

    // The race the stale farm can't show, on the config's two slots:
    // both jobs claim while the cache still says warm, because the
    // held inspect keeps the background probe from learning
    // anything first. One of them preflights and pays the could-not-run.
    // The other was claimed too early for admission to save it, so
    // it's the gate that has to: it rechecks the cache after the
    // correction and goes back to the queue refused, with
    // max_attempts still whole. Which job preflights first doesn't
    // matter and isn't asserted.
    let mut farm = Farm::new("raced-image");
    let (bin, log) = fake_cli(&farm.dir, "docker", "ok", &image);
    farm.worker(profiles(&bin));
    let id = farm.submit("warm", "boxed", 60);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "warm first: {s}");
    let toggle = image_absent_toggle(&log);
    std::fs::write(&toggle, "hold").unwrap();
    let raced = [
        farm.submit("raced-a", "boxed", 60),
        farm.submit("raced-b", "boxed", 60),
    ];
    for id in &raced {
        farm.wait_state(id, &["running"]);
    }
    // Past the gate and into the held inspect, so releasing now
    // can't let a background round refuse both jobs instead.
    planning(&farm, &[&raced[0], &raced[1]]);
    std::fs::write(PathBuf::from(format!("{}.release", toggle.display())), "").unwrap();
    let settled = wait_until("both raced jobs settled", || {
        let s: Vec<Value> = raced
            .iter()
            .map(|id| farm.call("status", json!({ "job_id": id })))
            .collect();
        s.iter()
            .all(|s| s["job"]["state"] != "running")
            .then_some(s)
    });
    // Host work claims a freed slot, and the advertisement then
    // shows neither job's accounting left behind.
    let behind = farm.submit("behind", "plain", 60);
    let s = farm.wait_state(&behind, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "host work behind cold: {s}");
    wait_until("no accounting left", || {
        (farm.call("queue", json!({}))["workers"][0]["ad"]["running"] == 0).then_some(())
    });
    let mut states: Vec<&str> = settled
        .iter()
        .map(|s| s["job"]["state"].as_str().unwrap())
        .collect();
    states.sort_unstable();
    assert_eq!(
        states,
        ["could_not_run", "queued"],
        "one job should pay for the flipped image: {settled:?}"
    );
    for s in &settled {
        let attempts = s["job"]["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1, "{s}");
        assert!(
            attempts[0]["reason"]
                .as_str()
                .unwrap_or("")
                .contains("image-absent"),
            "{s}"
        );
        if s["job"]["state"] == "queued" {
            assert_eq!(attempts[0]["outcome"], "refused", "{s}");
            assert_eq!(s["job"]["exit_code"], Value::Null, "{s}");
            assert_eq!(s["job"]["missing_outputs"], json!([]), "{s}");
            assert!(
                farm.call("status", json!({ "job_id": s["job"]["id"] }))["explain"]
                    .as_str()
                    .unwrap_or("")
                    .contains("image not ready for profile boxed"),
                "{s}"
            );
        } else {
            assert_eq!(attempts[0]["outcome"], "could_not_run", "{s}");
        }
    }
    assert_eq!(
        calls(&log).iter().filter(|c| c[0] == "run").count(),
        1,
        "only the warm job ran: {:?}",
        calls(&log)
    );
}

#[test]
fn wall_timeout_only_runs_only_where_controllers_are_missing() {
    if !amd64() {
        return;
    }
    // The reported box (#3172 farmd-controllers-missing), as a fake
    // CLI: rootless Podman, cgroup v2, overlay, the pinned image
    // present, and cgroupControllers []. An ordinary profile still
    // refuses every job, doctor names the administrator's delegation,
    // and only the profile whose operator named wall-timeout-only
    // runs -- uncapped, trusted, one slot, and saying so everywhere.
    let mut farm = Farm::new("wall");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bare, bare_log) = fake_cli(&farm.dir, "podman-bare", "podman-no-controllers", &image);
    let (slow, slow_log) = fake_cli(
        &farm.dir,
        "podman-slow",
        "podman-no-controllers-slow",
        &image,
    );
    let (full, full_log) = fake_cli(&farm.dir, "podman-full", "podman", &image);
    let ex = |bin: &Path, limits: &str| {
        json!({"kind": "podman", "image": image, "binary": bin.to_string_lossy(),
               "pids": 64, "limits": limits})
    };
    let one_slot = |farm: &Farm, profiles: Value| {
        let cfg = farm.config(profiles);
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        v["slots"] = json!(1);
        v["allowed_submitters"] = json!(["me"]);
        std::fs::write(&cfg, v.to_string()).unwrap();
        cfg
    };
    let mut wall = ex(&bare, "wall-timeout-only");
    wall["empty_mounts"] = json!(["/test"]);
    let profiles = json!({
        "plain": profile(vec!["/guest".into()], ex(&bare, "cgroup")),
        "wall": profile(vec!["/guest".into()], wall),
        "slow": profile(vec!["/guest".into()], ex(&slow, "wall-timeout-only")),
        "stale": profile(vec!["/guest".into()], ex(&full, "wall-timeout-only")),
    });
    let cfg = one_slot(&farm, profiles.clone());
    let mut c = Command::new(BIN);
    c.args(["doctor", "--config"]).arg(&cfg);
    let out = clean_env(&mut c).output().unwrap();
    let text = text_of(&out);
    assert!(
        !out.status.success(),
        "a refused profile read healthy:\n{text}"
    );
    for want in [
        "runtime-controllers-missing: podman cgroup controllers [] lack [\"cpu\", \"memory\", \"pids\"]: jobs refuse",
        "user@.service.d",
        "Delegate=cpu memory pids",
        "daemon-reload",
        "limits wall-timeout-only:",
        "no cgroup CPU, memory, or pids limits",
        "limits-wall-timeout-unneeded",
    ] {
        assert!(text.contains(want), "doctor missing {want:?}:\n{text}");
    }
    assert!(
        !text.contains("CPU quota"),
        "doctor claimed a quota nobody enforces:\n{text}"
    );
    // Alone, the wall profile is healthy: jobs really can run there,
    // and doctor's exit shouldn't pretend otherwise.
    let cfg_wall = one_slot(&farm, json!({"wall": profiles["wall"].clone()}));
    let mut c = Command::new(BIN);
    c.args(["doctor", "--config"]).arg(&cfg_wall);
    let out = clean_env(&mut c).output().unwrap();
    assert!(out.status.success(), "{}", text_of(&out));
    // A service sits in its own cgroup, so the controllers preflight
    // judged aren't the ones that would run the job.
    let mut c = Command::new(BIN);
    c.args(["doctor", "--config"]).arg(&cfg_wall);
    clean_env(&mut c);
    c.env("CONTAINER_HOST", "unix:///run/user/1000/podman.sock");
    let out = c.output().unwrap();
    assert!(
        !out.status.success() && text_of(&out).contains("limits-runtime-service-unproven"),
        "{}",
        text_of(&out)
    );

    let cfg = one_slot(&farm, profiles);
    let c = farm.spawn_worker(&cfg, None);
    farm.workers.push(c);
    // The advertisement carries the policy before any job lands.
    let q = wait_until("wall profile advertised", || {
        let q = farm.call("queue", json!({}));
        q.to_string().contains("wall-timeout-only").then_some(q)
    });
    let ads = q["workers"][0]["ad"]["profiles"].as_array().unwrap();
    let policy = |name: &str| {
        ads.iter()
            .find(|p| p["name"] == name)
            .map(|p| p.get("limits").cloned())
    };
    assert_eq!(
        policy("wall"),
        Some(Some(json!("wall-timeout-only"))),
        "{q}"
    );
    assert_eq!(policy("plain"), Some(None), "the default moved: {q}");

    // Default first: nothing about the new field lets an ordinary
    // profile onto an undelegated box.
    let id = farm.submit("plain", "plain", 60);
    let s = farm.wait_state(&id, &["could_not_run", "succeeded", "failed"]);
    assert_eq!(s["job"]["state"], "could_not_run", "{s}");
    assert!(s.to_string().contains("runtime-controllers-missing"), "{s}");
    assert!(
        calls(&bare_log).iter().all(|c| c[0] != "run"),
        "refused runtime ran"
    );

    let id = farm.submit_milli("wall", "wall", 60, 1500);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let reason = s["job"]["result_reason"].as_str().unwrap();
    assert!(
        reason.starts_with("limits=wall-timeout-only (") && reason.contains("60s wall timeout"),
        "{reason}"
    );
    assert!(
        s["job"]["attempts"][0].get("peaks").is_none(),
        "peaks invented: {s}"
    );
    let run = calls(&bare_log)
        .into_iter()
        .find(|c| c[0] == "run")
        .expect("wall job never ran");
    let joined = run.join(" ");
    for want in [
        "--cgroups=disabled",
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--pid=private",
        "--no-hosts",
        "--privileged=false",
        // Declarations still size the tmpfs caps and the thread caps.
        "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=16777216",
        "--tmpfs=/test:rw,nosuid,nodev,mode=1777,size=33554432",
        "--env MAKEFLAGS=-j2",
        ":/work:rw",
        ":/checkout:ro",
    ] {
        assert!(joined.contains(want), "run argv missing {want:?}: {joined}");
    }
    for banned in [
        "--cpus=",
        "--memory=",
        "--memory-swap=",
        "--pids-limit=",
        "--cpuset-cpus=",
        "--cgroupns",
        "--cgroups=enabled",
        "--privileged=true",
        "sock",
    ] {
        assert!(
            !joined.contains(banned),
            "run argv carries {banned:?}: {joined}"
        );
    }
    assert!(
        !run.iter().any(|a| a == "--privileged"),
        "run argv carries bare --privileged: {joined}"
    );
    assert_eq!(
        run.iter().filter(|a| a.as_str() == "-v").count(),
        2,
        "a third bind appeared: {joined}"
    );

    // The one bound that's left, enforced: the worker stops the
    // recorded container at the wall timeout and proves removal,
    // even where the runtime's stop and kill don't end the CLI.
    let id = farm.submit("slow", "slow", 1);
    let s = farm.wait_state(&id, &["failed", "succeeded", "could_not_run"]);
    assert_eq!(s["job"]["state"], "failed", "{s}");
    let reason = s["job"]["result_reason"].as_str().unwrap();
    assert!(
        reason.starts_with("limits=wall-timeout-only (")
            && reason.contains("timeout: 1s exceeded")
            && reason.contains("gone: true"),
        "{reason}"
    );
    let seen = calls(&slow_log);
    for verb in ["run", "stop", "kill", "rm"] {
        assert!(
            seen.iter().any(|c| c[0] == verb),
            "timeout never {verb}: {seen:?}"
        );
    }
    // The slot came back, so the next job isn't queued behind a
    // container custody already proved gone.
    let id = farm.submit("wall-again", "wall", 60);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");

    // Delegated since: the stale opt-in refuses by name and runs
    // nothing, rather than staying uncapped after the repair.
    let id = farm.submit("stale", "stale", 60);
    let s = farm.wait_state(&id, &["could_not_run", "succeeded", "failed"]);
    assert_eq!(s["job"]["state"], "could_not_run", "{s}");
    let reason = s["job"]["result_reason"].as_str().unwrap();
    assert!(
        reason.starts_with("limits=wall-timeout-only (")
            && reason.contains("limits-wall-timeout-unneeded"),
        "{reason}"
    );
    assert!(
        calls(&full_log).iter().all(|c| c[0] != "run"),
        "stale opt-in ran"
    );
}

#[test]
fn wall_timeout_only_config_refusals() {
    let farm = Farm::new("wall-config");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let edit = |f: &Path, g: &dyn Fn(&mut Value)| {
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
        g(&mut v);
        std::fs::write(f, v.to_string()).unwrap();
    };
    let wall = |extra: Value| {
        let mut ex = json!({"kind": "podman", "image": image, "binary": "/bin/true",
                            "limits": "wall-timeout-only"});
        for (k, v) in extra.as_object().unwrap() {
            ex[k] = v.clone();
        }
        profile(vec!["/g".into()], ex)
    };
    // Two slots is the test config's own shape, so it speaks first;
    // one slot then wants the trusted submitters, and only both load.
    let f = farm.config(json!({"p": wall(json!({}))}));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(e.starts_with("limits-wall-timeout-slots: profile p"), "{e}");
    edit(&f, &|v| v["slots"] = json!(1));
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(
        e.starts_with("limits-trusted-submitters-required: profile p"),
        "{e}"
    );
    edit(&f, &|v| v["allowed_submitters"] = json!(["me"]));
    assert!(farmd::worker::load_config(&f).unwrap().profiles["p"]
        .executor
        .wall_timeout_only());
    for (name, p, why) in [
        (
            "partial",
            wall(json!({"limits": "cpu-only"})),
            "limits-not-allowlisted",
        ),
        (
            "docker",
            wall(json!({"kind": "docker"})),
            "limits-executor-unproven",
        ),
        (
            "oci",
            wall(json!({"kind": "oci-runner"})),
            "limits-executor-unproven",
        ),
        (
            "host",
            profile(
                vec!["/bin/true".into()],
                json!({"kind": "host", "limits": "wall-timeout-only"}),
            ),
            "limits-executor-unproven",
        ),
        (
            "device",
            wall(json!({"devices": [{"path": "/dev/kvm", "access": "rw"}]})),
            "limits-device-unproven",
        ),
        (
            "seccomp",
            wall(json!({"seccomp": "unconfined"})),
            "limits-widening-unproven",
        ),
        (
            "unmask",
            wall(json!({"unmask_proc": true})),
            "limits-widening-unproven",
        ),
        ("cpuset", pinned(wall(json!({}))), "cpuset-unenforceable"),
    ] {
        let f = farm.config(json!({"p": p}));
        edit(&f, &|v| {
            v["slots"] = json!(1);
            v["allowed_submitters"] = json!(["me"]);
        });
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(e.contains(why), "{name}: {e} want {why}");
    }
    // Network and governor live outside the executor, so each keeps
    // its own name at load rather than the generic policy one.
    let f = farm.config(json!({"p": wall(json!({}))}));
    edit(&f, &|v| {
        v["slots"] = json!(1);
        v["allowed_submitters"] = json!(["me"]);
        v["profiles"]["p"]["network"] = json!("egress");
    });
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(e.starts_with("limits-network-unproven"), "{e}");
    edit(&f, &|v| {
        v["profiles"]["p"]["network"] = json!("none");
        v["governor"] = json!({"profile": "devserver", "disk_quota": "ext4-image"});
    });
    let e = farmd::worker::load_config(&f).unwrap_err();
    assert!(e.starts_with("limits-governed-refused"), "{e}");
    // An ordinary two-slot worker with any submitter still loads
    // exactly as it did, cgroup named or not.
    let f = farm.config(json!({"p": wall(json!({"limits": "cgroup"}))}));
    assert!(!farmd::worker::load_config(&f).unwrap().profiles["p"]
        .executor
        .wall_timeout_only());
    // Reaping: an uncapped record with a cidfile is one farmd wrote
    // and a successor removes it, while the same record carrying a
    // governed name, a device, or a policy nobody allowlisted is
    // corrupt and stays.
    if amd64() {
        let (bin, _) = fake_cli(&farm.dir, "podman-reap", "podman-no-controllers", &image);
        for (dir, extra, name, ok) in [
            ("reap-wall", json!({}), None, true),
            (
                "reap-wall-named",
                json!({}),
                Some("farmd-j1-g1-0123456789abcdef"),
                false,
            ),
            (
                "reap-wall-device",
                json!({"devices": [{"path": "/dev/kvm", "access": "rw"}]}),
                None,
                false,
            ),
            (
                "reap-wall-partial",
                json!({"limits": "cpu-only"}),
                None,
                false,
            ),
        ] {
            let state = farm.dir.join(dir);
            let attempt = state.join("attempts/j1-g1");
            std::fs::create_dir_all(&attempt).unwrap();
            let mut ex = json!({"kind": "podman", "image": image,
                "binary": bin.to_string_lossy(), "pids": 64,
                "limits": "wall-timeout-only"});
            for (k, v) in extra.as_object().unwrap() {
                ex[k] = v.clone();
            }
            let mut record = json!({"executor": ex});
            if let Some(name) = name {
                record["name"] = json!(name);
            }
            std::fs::write(attempt.join("container.json"), record.to_string()).unwrap();
            std::fs::write(attempt.join("container.id"), "c".repeat(64)).unwrap();
            let r = farmd::executor::reap_recorded(&state);
            assert_eq!(r.is_ok(), ok, "{dir}: {r:?}");
            assert_eq!(attempt.join("container.json").exists(), !ok, "{dir}");
        }
    }
}

#[test]
fn daemon_down_custody_fails_holds_slot_and_blocks_restart() {
    if !amd64() {
        return;
    }
    let mut farm = Farm::new("custody");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, _) = fake_cli(&farm.dir, "docker", "daemon-down", &image);
    let profiles = json!({
        "boxed": profile(vec!["/guest".into()],
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy()})),
        "plain": profile(vec!["/bin/sh".into(), "-c".into(), "echo ok > {work}/out.txt".into()], json!({"kind": "host"})),
    });
    let cfg = farm.config(profiles);
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    v["slots"] = json!(1);
    std::fs::write(&cfg, v.to_string()).unwrap();
    let c = farm.spawn_worker(&cfg, None);
    farm.workers.push(c);

    // The job itself exits 0, but rm and inspect cannot reach the
    // daemon: not success, not "gone", records and slot retained.
    let id = farm.submit("boxed", "boxed", 60);
    let s = farm.wait_state(&id, &["failed", "succeeded", "could_not_run"]);
    assert_eq!(s["job"]["state"], "failed", "{s}");
    let reason = s["job"]["result_reason"].as_str().unwrap();
    assert!(
        reason.contains("container-custody-unproven")
            && reason.contains("Cannot connect to the Docker daemon")
            && reason.contains("gone: false"),
        "{reason}"
    );
    let attempt = farm.dir.join(format!("w1-state/attempts/{id}-g1"));
    assert!(attempt.join("container.json").exists(), "record deleted");
    assert!(attempt.join("container.id").exists(), "cidfile deleted");
    wait_until("slot still held", || {
        let q = farm.call("queue", json!({}));
        (q["workers"][0]["ad"]["running"] == 1).then_some(())
    });
    let next = farm.submit("plain", "plain", 60);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        farm.call("status", json!({"job_id": next}))["job"]["state"],
        "queued",
        "held slot claimed new work"
    );

    // A successor on the same state refuses to claim while the daemon
    // still cannot account for the container, and keeps the records.
    let mut w = farm.workers.pop().unwrap();
    let _ = w.kill();
    let _ = w.wait();
    let mut w = farm.spawn_worker(&cfg, None);
    let status = wait_until("restart refusal", || w.try_wait().unwrap());
    assert!(!status.success(), "restart claimed over unproven custody");
    assert!(attempt.join("container.json").exists());
    assert!(std::fs::read_to_string(farm.dir.join("w1.err"))
        .unwrap()
        .contains("container-custody-unproven"),);

    // Daemon back (inspect now answers no-such): the successor reaps
    // the recorded ID, drops the records, and the held work runs.
    fake_cli(&farm.dir, "docker", "ok", &image);
    let c = farm.spawn_worker(&cfg, None);
    farm.workers.push(c);
    let s = farm.wait_state(&next, &["succeeded", "failed"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    assert!(
        !attempt.join("container.json").exists(),
        "proven record kept"
    );
    assert!(!attempt.join("container.id").exists());
}

#[test]
fn relative_state_dir_mounts_absolute_and_call_is_bounded() {
    if !amd64() {
        return;
    }
    let mut farm = Farm::new("relative");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_cli(&farm.dir, "docker", "ok", &image);
    let cfg = farm.config(json!({
        "boxed": profile(vec!["/guest".into()],
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy()})),
    }));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    v["state_dir"] = json!("w1-state"); // the quickstart shape
    std::fs::write(&cfg, v.to_string()).unwrap();
    let c = farm.spawn_worker(&cfg, Some(&farm.dir.clone()));
    farm.workers.push(c);
    let id = farm.submit("boxed", "boxed", 60);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let run = calls(&log).into_iter().find(|c| c[0] == "run").unwrap();
    for a in &run {
        if a.contains(":/work:") || a.contains(":/checkout:") || a.ends_with("container.id") {
            assert!(a.starts_with('/'), "relative runtime path {a:?} in {run:?}");
        }
    }
    // Proven removal dropped the custody records.
    let attempt = farm.dir.join(format!("w1-state/attempts/{id}-g1"));
    assert!(!attempt.join("container.json").exists());

    // A CLI that exits leaving a helper holding stdout does not
    // stretch the call to the helper's lifetime.
    let (bin, _) = fake_cli(&farm.dir, "helper", "helper", &image);
    let ex = farmd::executor::Executor {
        kind: "docker".into(),
        image: Some(image),
        binary: Some(bin.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let t = Instant::now();
    let (lines, healthy) = ex.doctor("helper", "none", false, false);
    assert!(healthy, "{lines:?}");
    assert!(
        t.elapsed() < Duration::from_secs(4),
        "doctor took {:?}",
        t.elapsed()
    );
}

#[test]
fn reap_retains_unparsable_idless_and_absent_runtime_records() {
    let farm = Farm::new("reap");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    for (name, record, cid) in [
        ("bad-g1", "not json".to_string(), Some("c".repeat(64))),
        (
            "idless-g1",
            json!({"executor": {"kind": "docker", "image": image, "binary": "/nonexistent/docker"}})
                .to_string(),
            None,
        ),
        (
            "absent-g1",
            json!({"executor": {"kind": "docker", "image": image, "binary": "/nonexistent/docker"}})
                .to_string(),
            Some("c".repeat(64)),
        ),
    ] {
        let state = farm.dir.join(name);
        let dir = state.join("attempts").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("container.json"), record).unwrap();
        if let Some(cid) = &cid {
            std::fs::write(dir.join("container.id"), cid).unwrap();
        }
        let e = farmd::executor::reap_recorded(&state).unwrap_err();
        assert!(e.contains("container-custody-unproven"), "{name}: {e}");
        assert!(dir.join("container.json").exists(), "{name}: record deleted");
        assert_eq!(dir.join("container.id").exists(), cid.is_some(), "{name}");
    }
    // A record farmd couldn't have written isn't reaped on trust,
    // even where the runtime would happily prove removal: /build is
    // Podman-only, an empty mount is allowlisted and Podman-only, and
    // an identity never rides beside a device.
    let (bin, log) = fake_cli(&farm.dir, "reap-fake", "ok", &image);
    for (name, executor) in [
        (
            "docker-build-g1",
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy(),
                "build_mount": true}),
        ),
        (
            "docker-empty-mount-g1",
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy(),
                "empty_mounts": ["/test"]}),
        ),
        (
            "unlisted-empty-mount-g1",
            json!({"kind": "podman", "image": image, "binary": bin.to_string_lossy(),
                "empty_mounts": ["/etc"]}),
        ),
        (
            "duplicate-empty-mount-g1",
            json!({"kind": "podman", "image": image, "binary": bin.to_string_lossy(),
                "empty_mounts": ["/test", "/test"]}),
        ),
        (
            "identity-device-g1",
            json!({"kind": "podman", "image": image, "binary": bin.to_string_lossy(),
                "identity": {"uid": 0, "gid": 0},
                "devices": [{"path": "/dev/kvm", "access": "rw"}]}),
        ),
    ] {
        let state = farm.dir.join(name);
        let dir = state.join("attempts").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("container.json"),
            json!({"executor": executor}).to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("container.id"), "c".repeat(64)).unwrap();
        let e = farmd::executor::reap_recorded(&state).unwrap_err();
        assert!(e.contains("container-custody-unproven"), "{name}: {e}");
        assert!(
            dir.join("container.json").exists(),
            "{name}: record deleted"
        );
    }
    assert!(
        calls(&log).is_empty(),
        "a refused record reached the runtime"
    );
    // The valid shape farmd does write still reaps, so the check
    // above isn't retaining every record that names a mount.
    let state = farm.dir.join("empty-mount-g1");
    let dir = state.join("attempts").join("empty-mount-g1");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("container.json"),
        json!({"executor": {"kind": "podman", "image": image,
            "binary": bin.to_string_lossy(), "empty_mounts": ["/test"]}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(dir.join("container.id"), "c".repeat(64)).unwrap();
    farmd::executor::reap_recorded(&state).unwrap();
    assert!(
        !dir.join("container.json").exists(),
        "proven removal kept its record"
    );
}

const RUNTIME_ENV: [&str; 9] = [
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "CONTAINER_HOST",
    "CONTAINER_CONNECTION",
    "CONTAINERS_CONF",
    "CONTAINERS_CONF_OVERRIDE",
    "CONTAINERS_STORAGE_CONF",
    "PODMAN_CONNECTIONS_CONF",
];
fn clean_env(c: &mut Command) -> &mut Command {
    for k in RUNTIME_ENV {
        c.env_remove(k);
    }
    c
}
fn text_of(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn remote_runtime_env_refuses_local_unix_and_conf_scrub() {
    if !amd64() {
        return;
    }
    let farm = Farm::new("ambient");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let doctor = |cfg: &Path, envs: &[(&str, &str)]| {
        let mut c = Command::new(BIN);
        c.args(["doctor", "--config"]).arg(cfg);
        clean_env(&mut c);
        for (k, v) in envs {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        (out.status.success(), text_of(&out))
    };
    let last_env = |log: &Path| -> Value {
        serde_json::from_str(
            std::fs::read_to_string(format!("{}.env", log.display()))
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap()
    };

    // Docker: a remote daemon or a named context refuses before the
    // CLI is ever spawned; a local rootless unix socket is kept.
    let (bin, log) = fake_cli(&farm.dir, "docker", "ok", &image);
    let cfg = farm.config(json!({"boxed": profile(vec!["/guest".into()],
        json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy()}))}));
    for (k, v) in [
        ("DOCKER_HOST", "tcp://192.0.2.1:2376"),
        ("DOCKER_HOST", "ssh://other-box"),
        ("DOCKER_HOST", "unix://other-box/run/docker.sock"),
        ("DOCKER_CONTEXT", "remote-box"),
    ] {
        let (ok, text) = doctor(&cfg, &[(k, v)]);
        assert!(
            !ok && text.contains("runtime-remote-refused") && text.contains(k),
            "{k}={v}: {text}"
        );
        assert!(calls(&log).is_empty(), "{k}={v}: runtime was called");
    }
    // Persisted, not ambient: `currentContext` in $DOCKER_CONFIG (or
    // ~/.docker) names a remote context with no env var to refuse, so
    // every call pins the endpoint itself. No host pins Docker's
    // built-in local `default` context — the config directory itself
    // stays, it is the operator's auth store — and a validated unix
    // host is pinned alone, since DOCKER_HOST outranks any context.
    let dcfg = farm.dir.join("docker-config");
    std::fs::create_dir_all(&dcfg).unwrap();
    std::fs::write(
        dcfg.join("config.json"),
        r#"{"currentContext":"remote-box"}"#,
    )
    .unwrap();
    let dcfg = dcfg.to_string_lossy().into_owned();
    let (ok, text) = doctor(&cfg, &[("DOCKER_CONFIG", &dcfg), ("DOCKER_HOST", "")]);
    assert!(ok, "{text}");
    let env = last_env(&log);
    assert_eq!(
        env["DOCKER_CONTEXT"], "default",
        "persisted context not pinned: {env}"
    );
    assert!(env["DOCKER_HOST"].is_null(), "{env}");
    assert_eq!(env["DOCKER_CONFIG"], dcfg);
    let (ok, text) = doctor(
        &cfg,
        &[
            ("DOCKER_CONFIG", &dcfg),
            ("DOCKER_HOST", "unix:///run/user/1000/docker.sock"),
            ("DOCKER_CONTEXT", "default"),
        ],
    );
    assert!(ok, "{text}");
    let env = last_env(&log);
    assert_eq!(env["DOCKER_HOST"], "unix:///run/user/1000/docker.sock");
    assert!(env["DOCKER_CONTEXT"].is_null(), "{env}");

    // Custody rides the same refusal: a remote daemon that would
    // answer "no such container" (the fake inspect does) proves
    // nothing, so the successor refuses and keeps both records.
    let attempt = farm.dir.join("w1-state/attempts/dead-g1");
    std::fs::create_dir_all(&attempt).unwrap();
    std::fs::set_permissions(
        farm.dir.join("w1-state"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    std::fs::write(
        attempt.join("container.json"),
        json!({"executor": {"kind": "docker", "image": image,
            "binary": bin.to_string_lossy()}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(attempt.join("container.id"), "c".repeat(64)).unwrap();
    let called = calls(&log).len();
    let mut c = Command::new(BIN);
    c.args(["worker", "--config"])
        .arg(&cfg)
        .args([
            "--server",
            &farm.addr,
            "--server-key",
            &farm.key,
            "--token-file",
        ])
        .arg(farm.dir.join("w1.token"));
    clean_env(&mut c).env("DOCKER_HOST", "tcp://192.0.2.1:2376");
    let out = c.output().unwrap();
    let text = text_of(&out);
    assert!(
        !out.status.success() && text.contains("container-custody-unproven"),
        "{text}"
    );
    assert!(text.contains("runtime-remote-refused"), "{text}");
    assert!(attempt.join("container.json").exists() && attempt.join("container.id").exists());
    assert_eq!(calls(&log).len(), called, "remote daemon was consulted");

    // Podman: same for CONTAINER_HOST / a named connection, and an
    // inherited containers.conf (default volumes would be a third
    // mount) never reaches the CLI, storage_root or not.
    let (bin, log) = fake_cli(&farm.dir, "podman", "podman-ok", &image);
    let cfg = farm.config(json!({"boxed": profile(vec!["/guest".into()],
        json!({"kind": "podman", "image": image, "binary": bin.to_string_lossy()}))}));
    for (k, v) in [
        ("CONTAINER_HOST", "ssh://other-box/run/podman.sock"),
        ("CONTAINER_HOST", "tcp://192.0.2.1:8080"),
        ("CONTAINER_CONNECTION", "prod"),
    ] {
        let (ok, text) = doctor(&cfg, &[(k, v)]);
        assert!(
            !ok && text.contains("runtime-remote-refused") && text.contains(k),
            "{k}={v}: {text}"
        );
        assert!(calls(&log).is_empty(), "{k}={v}: runtime was called");
    }
    // Podman's persisted equivalent, checked against the real CLI:
    // a default connection / `active_service` alone stays local, but
    // settled containers.conf `engine.remote=true` — or `engine.env`
    // smuggling CONTAINER_HOST/CONTAINER_CONNECTION, which even beats
    // a process CONTAINER_HOST — moves a bare call to that service,
    // and `--remote=false` does not undo it. farmd's own
    // CONTAINERS_CONF_OVERRIDE, loaded last, is the pin: remote off,
    // engine env empty, the rest of the settled config still applies.
    // An empty CONTAINER_HOST is removed, not kept: Podman reads its
    // mere presence as remote.
    let xdg = farm.dir.join("xdg");
    std::fs::create_dir_all(xdg.join("containers")).unwrap();
    std::fs::write(
        xdg.join("containers/containers.conf"),
        "[engine]\nremote=true\nactive_service=\"far\"\n\
         env=[\"CONTAINER_HOST=tcp://192.0.2.1:8080\", \"CONTAINER_CONNECTION=far\"]\n\
         [engine.service_destinations.far]\nuri=\"tcp://192.0.2.1:8080\"\n",
    )
    .unwrap();
    std::fs::write(
        xdg.join("containers/podman-connections.json"),
        r#"{"Connection":{"Default":"far","Connections":{"far":{"URI":"tcp://192.0.2.1:8080"}}}}"#,
    )
    .unwrap();
    let xdg = xdg.to_string_lossy().into_owned();
    // The list grants clear too, and they're spelled
    // [{append=false}] rather than []: a settled list carrying
    // {append=true} keeps its entries through a later empty list
    // (checked against Podman 5.8.5), so an empty pin wouldn't
    // clear a planted mount at all. Container env keeps Podman's
    // own PATH. There's no default_capabilities line, because an
    // empty one means the engine defaults get added and
    // --cap-drop=ALL is the one doing that work.
    let pin = "[engine]\nremote=false\nenv=[{append=false}]\n[network]\npasta_options=[{append=false}]\n[containers]\ndevices=[{append=false}]\nvolumes=[{append=false}]\nmounts=[{append=false}]\nprivileged=false\nenv=[\"PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\", {append=false}]\nenv_host=false\nannotations=[{append=false}]\ncgroup_conf=[{append=false}]\n";
    let (ok, text) = doctor(
        &cfg,
        &[
            ("XDG_CONFIG_HOME", &xdg),
            ("CONTAINER_HOST", ""),
            ("CONTAINER_CONNECTION", ""),
            ("CONTAINERS_CONF", "/ambient/containers.conf"),
            ("CONTAINERS_CONF_OVERRIDE", "/ambient/override.conf"),
            ("PODMAN_CONNECTIONS_CONF", "/ambient/connections.json"),
        ],
    );
    assert!(ok, "{text}");
    let env = last_env(&log);
    assert_eq!(
        env["CONTAINERS_CONF_OVERRIDE_CONTENT"], pin,
        "persisted remote not pinned local: {env}"
    );
    assert!(env["CONTAINER_HOST"].is_null(), "{env}");
    assert!(env["CONTAINER_CONNECTION"].is_null(), "{env}");
    assert!(env["CONTAINERS_CONF"].is_null(), "{env}");
    assert!(env["PODMAN_CONNECTIONS_CONF"].is_null(), "{env}");
    let (ok, text) = doctor(
        &cfg,
        &[
            ("XDG_CONFIG_HOME", &xdg),
            ("CONTAINER_HOST", "unix:///run/user/1000/podman/podman.sock"),
            ("CONTAINERS_CONF", "/ambient/containers.conf"),
            ("CONTAINERS_CONF_OVERRIDE", "/ambient/override.conf"),
            ("PODMAN_CONNECTIONS_CONF", "/ambient/connections.json"),
            ("CONTAINERS_STORAGE_CONF", "/operator/storage.conf"),
        ],
    );
    assert!(ok, "{text}");
    let env = last_env(&log);
    assert_eq!(
        env["CONTAINER_HOST"],
        "unix:///run/user/1000/podman/podman.sock"
    );
    assert!(
        env["CONTAINERS_CONF"].is_null(),
        "ambient conf reached CLI: {env}"
    );
    // The pin rides the unix-service call too: engine.env would
    // otherwise outrank the validated host.
    assert_eq!(env["CONTAINERS_CONF_OVERRIDE_CONTENT"], pin, "{env}");
    assert!(env["PODMAN_CONNECTIONS_CONF"].is_null(), "{env}");
    // No storage_root configured, so the operator's store still applies.
    assert_eq!(env["CONTAINERS_STORAGE_CONF"], "/operator/storage.conf");
}

#[test]
fn bare_doctor_reports_only_runtimes_on_path() {
    let farm = Farm::new("bare-doctor");
    let bin = farm.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // A healthy Podman (no cpuset controller: bare doctor asks for
    // no set, so that alone cannot fail it), plus a non-executable docker that is not on
    // PATH in any sense exec would recognise.
    std::fs::write(
        bin.join("podman"),
        "#!/bin/sh\necho '{\"version\":{\"Version\":\"0-fake\"},\"host\":{\"arch\":\"amd64\",\"cgroupVersion\":\"v2\",\"cgroupControllers\":[\"cpu\",\"memory\",\"pids\"],\"security\":{\"rootless\":true}},\"store\":{\"graphRoot\":\"/fake\",\"graphDriverName\":\"overlay\"}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(bin.join("podman"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(bin.join("docker"), "#!/bin/sh\nexit 1\n").unwrap();
    let bare = || {
        let mut c = Command::new(BIN);
        c.arg("doctor").env("PATH", &bin);
        clean_env(&mut c);
        let out = c.output().unwrap();
        (out.status.success(), text_of(&out))
    };
    let (ok, text) = bare();
    assert!(ok, "Podman-only box's bare doctor failed:\n{text}");
    assert!(
        text.contains("executor host") && text.contains("executor podman"),
        "{text}"
    );
    assert!(!text.contains("docker"), "absent runtime reported:\n{text}");

    std::fs::remove_file(bin.join("podman")).unwrap();
    let (ok, text) = bare();
    assert!(ok, "{text}");
    assert!(
        text.contains("executor host") && !text.contains("podman"),
        "{text}"
    );
}

fn governed_job(memory: u64) -> farmd::Job {
    serde_json::from_value(json!({
        "schema": "farmd/job/v1", "id": "j1", "sequence": 1, "submitter": "me",
        "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
        "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
        "log_truncated": false, "artifacts": [], "missing_outputs": [],
        "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null,
        "spec": {"idempotency_key": "k", "label": "k", "class": "ci", "profile": "boxed",
            "input": {"kind": "none"},
            "resources": {"cpus": 2, "cpu_millicores": 2000, "memory_bytes": memory,
                "disk_bytes": 32*1024*1024u64, "exclusive": false},
            "requirements": [], "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
    .unwrap()
}

/// The governed split contract against a fake Podman, spawned through
/// the real `__exec --runtime` trampoline into a stand-in leaf: argv,
/// the endpoint pin fd after two execs, recorded-name custody where
/// nothing was created, capability refusals, and doctor. The real
/// nesting is `governed_podman_in_the_job_cgroup`.
#[test]
fn governed_split_plan_custody_and_doctor() {
    if !amd64() {
        return;
    }
    let farm = Farm::new("govfake");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_cli(&farm.dir, "podman", "podman-ok", &image);
    let ex = farmd::executor::Executor {
        kind: "podman".into(),
        image: Some(image.clone()),
        binary: Some(bin.to_string_lossy().into_owned()),
        pids: 128,
        storage_root: Some(farm.dir.join("storage")),
        ..Default::default()
    };
    let dirs = |name: &str| {
        let attempt = farm.dir.join(name);
        for d in ["work", "checkout", "leaf"] {
            std::fs::create_dir_all(attempt.join(d)).unwrap();
        }
        attempt
    };
    let plan = |ex: &farmd::executor::Executor, attempt: &Path, memory: u64, network: &str| {
        farmd::executor::plan(
            ex,
            &["/guest".to_string()],
            &governed_job(memory),
            &farmd::executor::AttemptDirs {
                attempt,
                work: &attempt.join("work"),
                checkout: &attempt.join("checkout"),
            },
            network,
            Some(&[200, 201]),
            Some(&farmd::executor::GovernedJob {
                leaf: attempt.join("leaf"),
                generation: 3,
                exe: PathBuf::from(BIN),
            }),
        )
    };
    let attempt = dirs("a-g3");
    let mut p = plan(&ex, &attempt, 384 << 20, "none").unwrap();
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(attempt.join("container.json")).unwrap())
            .unwrap();
    let name = record["name"].as_str().unwrap().to_string();
    assert!(
        name.starts_with("farmd-j1-g3-") && name.len() == 12 + 16,
        "{name}"
    );
    // Inherited delegation must not reach the runtime.
    p.program
        .env("FARMD_DELEGATED_CGROUP", "/sys/fs/cgroup/elsewhere")
        .env("DAGRUN_DELEGATED_CGROUP", "/sys/fs/cgroup/elsewhere");
    let out = p.program.output().unwrap();
    assert!(out.status.success(), "{}", text_of(&out));
    assert!(
        !std::fs::read_to_string(attempt.join("leaf/cgroup.procs"))
            .unwrap()
            .trim()
            .is_empty(),
        "trampoline never entered the leaf"
    );
    let run = calls(&log)
        .into_iter()
        .find(|a| a.iter().any(|x| x == "--cgroups=split"))
        .expect("no split run call");
    println!("governed run argv: {run:?}");
    for want in [
        "--network=none",
        "--cpus=2.000",
        &format!("--memory={}", 256 << 20),
        &format!("--memory-swap={}", 256 << 20),
        "--pids-limit=128",
        &format!("--tmpfs=/tmp:rw,noexec,nosuid,nodev,size={}", 64 << 20),
        &format!("--tmpfs=/run:rw,noexec,nosuid,nodev,size={}", 16 << 20),
        &format!("--tmpfs=/var/tmp:rw,noexec,nosuid,nodev,size={}", 32 << 20),
        "--root",
        "--runroot",
    ] {
        assert!(run.iter().any(|x| x == want), "{want} in {run:?}");
    }
    assert_eq!(
        run[run.iter().position(|x| x == "--name").unwrap() + 1],
        name
    );
    assert!(
        !run.iter().any(|x| x.starts_with("--cpuset-cpus")),
        "root cpuset copied into the container: {run:?}"
    );
    let envs: Vec<Value> = std::fs::read_to_string(format!("{}.env", log.display()))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let env = envs.last().unwrap();
    assert!(
        env["CONTAINERS_CONF_OVERRIDE_CONTENT"]
            .as_str()
            .is_some_and(|c| c.contains("remote=false")),
        "pin fd lost across the trampoline: {env}"
    );
    assert!(env["CONTAINER_HOST"].is_null(), "{env}");
    assert!(env["FARMD_DELEGATED_CGROUP"].is_null(), "{env}");
    assert!(env["DAGRUN_DELEGATED_CGROUP"].is_null(), "{env}");
    // ID custody where the runtime wrote one.
    let custody = p.container.as_ref().unwrap().finish();
    assert!(custody.proven, "{}", custody.text);
    assert!(calls(&log)
        .iter()
        .any(|a| a.contains(&"rm".to_string()) && a.contains(&"c".repeat(64))));

    // A delegated attempt through the same trampoline: the
    // annotation is the only argv the grant itself adds, the hook
    // JSON carries this attempt's leaf, and the pin the fake runtime
    // reads back after two execs points hooks_dir at the per-attempt
    // directory from its one [engine] table. Doctor names the grant,
    // and neither half of the probed combination may go missing.
    let del = farmd::executor::Executor {
        delegated_cgroup: true,
        seccomp: "unconfined".into(),
        systempaths_unconfined: true,
        ..ex.clone()
    };
    let (lines, healthy) = del.doctor("nested", "none", true, true);
    let text = lines.join("\n");
    assert!(healthy, "{text}");
    assert!(text.contains("delegated cgroup: a prestart hook"), "{text}");
    assert!(
        text.contains("strictly inside this attempt's leaf"),
        "{text}"
    );
    assert!(text.contains("raise the payload caps"), "{text}");
    for missing in [
        farmd::executor::Executor {
            systempaths_unconfined: false,
            ..del.clone()
        },
        farmd::executor::Executor {
            seccomp: "runtime-default".into(),
            ..del.clone()
        },
    ] {
        let e = plan(&missing, &dirs("g-g3"), 384 << 20, "none")
            .err()
            .unwrap();
        assert!(
            e.starts_with("delegated-cgroup-combination-unproven"),
            "{e}"
        );
        let (lines, healthy) = missing.doctor("nested", "none", true, true);
        assert!(
            !healthy
                && lines
                    .join("\n")
                    .contains("delegated-cgroup-combination-unproven")
        );
    }
    let attempt = dirs("h-g3");
    let mut p = plan(&del, &attempt, 384 << 20, "none").unwrap();
    let record = std::fs::read_to_string(attempt.join("container.json")).unwrap();
    assert!(record.contains(r#""delegated_cgroup":true"#), "{record}");
    let hook: Value = serde_json::from_str(
        &std::fs::read_to_string(attempt.join("hooks/farmd-cgroup.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(hook["stages"], json!(["prestart"]), "{hook}");
    assert_eq!(
        hook["when"]["annotations"],
        json!({"^farmd.delegated-cgroup$": "^1$"}),
        "{hook}"
    );
    assert_eq!(hook["hook"]["args"][1], "__cgroup-hook", "{hook}");
    assert_eq!(
        hook["hook"]["args"][2],
        attempt.join("leaf").to_string_lossy().into_owned(),
        "the hook judges against the leaf farmd planned, not the document: {hook}"
    );
    // A hooks directory this plan didn't make could carry another
    // hook beside farmd's, so planning over one refuses.
    let attempt2 = dirs("i-g3");
    std::fs::create_dir(attempt2.join("hooks")).unwrap();
    std::fs::write(attempt2.join("hooks/planted.json"), "{}").unwrap();
    let e = plan(&del, &attempt2, 384 << 20, "none").err().unwrap();
    assert!(e.starts_with("cgroup-hook: hooks directory"), "{e}");
    let out = p.program.output().unwrap();
    assert!(out.status.success(), "{}", text_of(&out));
    let run = calls(&log)
        .into_iter()
        .rfind(|a| a.iter().any(|x| x == "--cgroups=split"))
        .expect("no delegated run call");
    let at = run
        .iter()
        .position(|x| x == "--annotation")
        .expect("no annotation");
    assert_eq!(run[at + 1], "farmd.delegated-cgroup=1", "{run:?}");
    for want in ["seccomp=unconfined", "systempaths=unconfined"] {
        assert!(run.iter().any(|x| x == want), "{want} in {run:?}");
    }
    let envs: Vec<Value> = std::fs::read_to_string(format!("{}.env", log.display()))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let pin = envs
        .iter()
        .rev()
        .find_map(|e| e["CONTAINERS_CONF_OVERRIDE_CONTENT"].as_str())
        .expect("pin fd lost across the trampoline");
    assert_eq!(pin.matches("[engine]").count(), 1, "{pin}");
    assert!(
        pin.contains(&format!(
            "hooks_dir=[{:?}, {{append=false}}]",
            attempt.join("hooks").to_string_lossy()
        )),
        "{pin}"
    );
    let custody = p.container.as_ref().unwrap().finish();
    assert!(custody.proven, "{}", custody.text);

    // Frozen before exec / crash mid-create: no cidfile, the exact
    // recorded name removes and inspect proves it gone.
    let attempt = dirs("b-g3");
    let p = plan(&ex, &attempt, 384 << 20, "none").unwrap();
    assert!(!attempt.join("container.id").exists());
    let custody = p.container.as_ref().unwrap().finish();
    assert!(custody.proven, "{}", custody.text);
    assert!(!attempt.join("container.json").exists());
    assert!(
        calls(&log)
            .iter()
            .any(|a| a.contains(&"rm".to_string())
                && a.iter().any(|x| x.starts_with("farmd-j1-g3-"))),
        "{:?}",
        calls(&log)
    );

    // Refusals, before any record: under the reserve, no split on
    // this Podman, and the unproven shapes (a nonexistent binary
    // proves those two never called a runtime).
    let attempt = dirs("c-g3");
    let e = plan(&ex, &attempt, 159 << 20, "none").err().unwrap();
    assert!(
        e.starts_with("governor-container-memory-under-reserve"),
        "{e}"
    );
    assert!(!attempt.join("container.json").exists());
    let (nosplit, _) = fake_cli(&farm.dir, "podman-old", "podman-no-split", &image);
    let old = farmd::executor::Executor {
        binary: Some(nosplit.to_string_lossy().into_owned()),
        ..ex.clone()
    };
    let e = plan(&old, &dirs("d-g3"), 384 << 20, "none").err().unwrap();
    assert!(e.starts_with("governor-container-split-unavailable"), "{e}");
    let absent = farmd::executor::Executor {
        binary: Some("/nonexistent/podman".into()),
        ..ex.clone()
    };
    let e = plan(&absent, &dirs("e-g3"), 384 << 20, "host")
        .err()
        .unwrap();
    assert!(e.starts_with("governor-container-network-unproven"), "{e}");
    let docker = farmd::executor::Executor {
        kind: "docker".into(),
        storage_root: None,
        ..absent.clone()
    };
    let e = plan(&docker, &dirs("f-g3"), 384 << 20, "none")
        .err()
        .unwrap();
    assert!(e.starts_with("governor-container-nesting-unproven"), "{e}");

    // Doctor claims split, the reserve, and the ext4 /work only
    // where the CLI names split; otherwise it refuses by name.
    let (lines, healthy) = ex.doctor("boxed", "none", true, true);
    let text = lines.join("\n");
    assert!(healthy, "{text}");
    for want in [
        "--cgroups=split",
        "134217728-byte runtime reserve",
        "runtime+payload+storage in the job cgroup",
        "setup/checkout outside caps",
        "/work is the declared ext4 image",
        "checkout, log, and image store outside",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
    assert!(!text.contains("no enforced container disk quota"), "{text}");
    let (lines, healthy) = old.doctor("boxed", "none", false, true);
    assert!(
        !healthy
            && lines
                .join("\n")
                .contains("governor-container-split-unavailable")
    );

    // A successor reaps by recorded name; a name this tree could
    // not have minted is a corrupt record, retained.
    for (dir, name, ok) in [
        ("reap-name", "farmd-j1-g3-0123456789abcdef", true),
        ("reap-bad", "-f", false),
    ] {
        let state = farm.dir.join(dir);
        let attempt = state.join("attempts/j1-g3");
        std::fs::create_dir_all(&attempt).unwrap();
        std::fs::write(
            attempt.join("container.json"),
            json!({"executor": {"kind": "podman", "image": image,
                "binary": bin.to_string_lossy(), "pids": 128},
                "name": name})
            .to_string(),
        )
        .unwrap();
        let r = farmd::executor::reap_recorded(&state);
        assert_eq!(r.is_ok(), ok, "{dir}: {r:?}");
        assert_eq!(attempt.join("container.json").exists(), !ok, "{dir}");
    }
    // A delegated record without its sibling grants is a shape farmd
    // couldn't have planned, so reaping retains it as corrupt
    // rather than trusting its name.
    let state = farm.dir.join("reap-delegated-only");
    let attempt = state.join("attempts/j1-g3");
    std::fs::create_dir_all(&attempt).unwrap();
    std::fs::write(
        attempt.join("container.json"),
        json!({"executor": {"kind": "podman", "image": image,
            "binary": bin.to_string_lossy(), "pids": 128,
            "delegated_cgroup": true},
            "name": "farmd-j1-g3-0123456789abcdef"})
        .to_string(),
    )
    .unwrap();
    assert!(farmd::executor::reap_recorded(&state).is_err());
    assert!(attempt.join("container.json").exists());
}

/// Delegated-scope controllers where this box can run the governed
/// container proof at all (scope, FUSE tools, a 4-core/512MiB base,
/// Podman naming split); a named skip, or a failure under
/// `FARMD_GOVERNOR_REQUIRED=1`, where it cannot.
fn governed_container_scope() -> Option<Vec<String>> {
    let scope = Command::new("systemd-run")
        .args([
            "--user", "--scope", "--collect", "--quiet", "--slice-inherit",
            "--slice=farmd", "-p", "Delegate=yes", "--", "python3", "-c",
            "rel=[l[3:].strip() for l in open('/proc/self/cgroup') if l.startswith('0::')][0]; print(open('/sys/fs/cgroup'+rel+'/cgroup.controllers').read())",
        ])
        .stderr(Stdio::null())
        .output();
    let controllers: Vec<String> = scope
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let own = std::fs::read_to_string("/proc/self/cgroup")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("0::").map(str::to_string))
        .unwrap_or_default();
    let (milli, memory, _) = farmd::governor::base(
        4000,
        512 * 1024 * 1024,
        &PathBuf::from("/sys/fs/cgroup").join(own.trim_start_matches('/')),
    );
    let on_path = |t: &str| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|d| d.join(t).exists())
    };
    let split = Command::new("podman")
        .args(["run", "--help"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("\"split\""));
    let ok = ["cpu", "memory", "pids"]
        .iter()
        .all(|c| controllers.iter().any(|x| x == c))
        && PathBuf::from("/dev/fuse").exists()
        && (test_fuse2fs().is_some() || on_path("fuse2fs"))
        && (on_path("fusermount3") || on_path("fusermount"))
        && (PathBuf::from("/usr/sbin/mkfs.ext4").exists() || on_path("mkfs.ext4"))
        && on_path("podman")
        && split
        && milli >= 4000
        && memory >= 512 * 1024 * 1024;
    // As the governor suite: farmd refuses a FUSE stack that
    // ignores O_TRUNC, so ask its mount-time probe and skip by
    // name there; a correct stack runs the full proof, and
    // FARMD_GOVERNOR_REQUIRED still fails.
    if ok {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        if let Err(e) =
            farmd::governor::probe_ext4_image(&PathBuf::from(base), test_fuse2fs().as_deref())
        {
            assert!(
                std::env::var("FARMD_GOVERNOR_REQUIRED").is_err(),
                "governor required but the ext4-image probe refuses: {e}"
            );
            eprintln!("SKIP governed container: ext4-image probe refuses on this host: {e}");
            return None;
        }
    }
    if !ok {
        assert!(
            std::env::var("FARMD_GOVERNOR_REQUIRED").is_err(),
            "governor required but governed-container scope unfit (controllers {controllers:?}, base {milli}/{memory}, split {split})"
        );
        eprintln!(
            "SKIP governed container: scope/tools/base/split unfit (controllers {controllers:?}, base {milli}/{memory}, split {split})"
        );
        return None;
    }
    Some(controllers)
}

/// Real governed Podman: runtime, payload, and storage inspected
/// inside the job cgroup while it runs, exact in-box caps over a
/// read-only cgroup, a payload-only OOM the CLI reports, ENOSPC in
/// the ext4 `/work`, and a desktop freeze whose cancel proves the
/// cgroup empty and the container gone. Shed burners, pids bombs,
/// reserve overflow, and a killed worker's successor are not claimed
/// here (the host governor suite and the fake custody tests carry
/// their parts; the probe measured shed on one box).
#[test]
fn governed_podman_in_the_job_cgroup() {
    let Some(controllers) = governed_container_scope() else {
        return;
    };
    let mut farm = Farm::new("govpodman");
    // Kill the recorded scope on the way out, frozen leaves thawed
    // first: the worker re-exec'd into it.
    struct Scope(PathBuf);
    impl Drop for Scope {
        fn drop(&mut self) {
            if let Ok(v) = std::fs::read_to_string(&self.0) {
                if let Ok(v) = serde_json::from_str::<Value>(&v) {
                    if let Some(cg) = v["cgroup"].as_str() {
                        if let Ok(es) = std::fs::read_dir(format!("{cg}/jobs")) {
                            for e in es.flatten() {
                                for d in [e.path(), e.path().join("supervisor")] {
                                    let _ = std::fs::write(d.join("cgroup.freeze"), "0");
                                }
                            }
                        }
                        let _ = std::fs::write(format!("{cg}/cgroup.kill"), "1");
                    }
                }
            }
        }
    }
    let _scope = Scope(farm.dir.join("w1-state/governor.json"));
    let storage = farm.dir.join("storage");
    let Some(image) = scratch_image(&farm.dir, &storage) else {
        assert!(
            std::env::var("FARMD_GOVERNOR_REQUIRED").is_err(),
            "governor required but no scratch image"
        );
        return;
    };
    let ex = json!({"kind": "podman", "image": image, "pids": 128, "storage_root": storage});
    let boxed = |mode: &str| {
        profile(
            vec!["/guest".into(), mode.into(), "/x".into(), "/y".into()],
            ex.clone(),
        )
    };
    let cpuset = controllers.iter().any(|c| c == "cpuset") && host_nproc().is_some();
    let mut profiles = json!({
        "long": boxed("long"), "caps": boxed("nproc"), "hog": boxed("hog"),
        "disk": boxed("disk"), "heart": boxed("heart")});
    if cpuset {
        profiles["pinned"] = pinned(boxed("nproc"));
    }
    let probe = farm.dir.join("probe.json");
    std::fs::write(&probe, r#"{"state":"idle","idle_secs":999}"#).unwrap();
    let mut cfg = json!({"state_dir": farm.dir.join("w1-state"), "slots": 2, "cpus": 4,
        "memory_bytes": 512*1024*1024u64, "disk_bytes": 1024*1024*1024u64,
        "poll_ms": 50, "renew_ms": 200, "profiles": profiles,
        "governor": {"profile": "desktop",
            "probe": {"kind": "file", "path": probe}, "probe_max_age_secs": 600,
            "idle_after_secs": 1, "ramp_interval_secs": 1, "poll_ms": 100,
            "external_cpu_block_percent": 95, "host_memory_reserve_percent": 0,
            "disk_quota": "ext4-image", "host_lock_file": farm.dir.join("gov.lock"),
            "cpu_ceiling_percent": 100, "memory_ceiling_percent": 100,
            "ramp_step_percent": 100}});
    if let Some(p) = test_fuse2fs() {
        cfg["governor"]["fuse2fs_path"] = json!(p);
    }
    let f = farm.dir.join("w1.json");
    std::fs::write(&f, cfg.to_string()).unwrap();
    let worker = farm.spawn_worker(&f, None);
    farm.workers.push(worker);
    let submit = |farm: &Farm, key: &str, prof: &str, milli: u64, outputs: Value| {
        farm.call(
            "submit",
            json!({"idempotency_key": key, "label": key, "class": "ci", "profile": prof,
                "input": {"kind": "none"},
                "resources": {"cpus": milli.div_ceil(1000), "cpu_millicores": milli,
                    "memory_bytes": 384*1024*1024u64, "disk_bytes": 32*1024*1024u64,
                    "exclusive": false},
                "requirements": [], "timeout_secs": 120, "max_attempts": 1,
                "outputs": outputs}),
        )["job"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let reason = |s: &Value| s["job"]["result_reason"].as_str().unwrap_or("").to_string();
    let governor = |farm: &Farm| -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(farm.dir.join("w1-state/governor.json")).unwrap_or_default(),
        )
        .unwrap_or(json!({}))
    };

    // Inspection while it runs: the split leaf holds runtime and
    // payload, storage beside them, all under the declared root.
    let id = submit(&farm, "long", "long", 1000, json!([]));
    let work = farm.dir.join(format!("w1-state/attempts/{id}-g1/work"));
    wait_until("governed container started", || {
        let s = farm.call("status", json!({"job_id": id}));
        assert!(
            !matches!(
                s["job"]["state"].as_str(),
                Some("failed" | "could_not_run" | "succeeded" | "aborted")
            ),
            "governed container ended before starting: {s}; log: {}; worker err: {}",
            std::fs::read_to_string(work.parent().unwrap().join("job.log")).unwrap_or_default(),
            std::fs::read_to_string(farm.dir.join("w1.err")).unwrap_or_default()
        );
        work.join("started").exists().then_some(())
    });
    let root = PathBuf::from(format!(
        "{}/job-{id}-g1",
        governor(&farm)["jobs_cgroup"].as_str().unwrap()
    ));
    let leaf = root.join("supervisor");
    let children: Vec<String> = std::fs::read_dir(&leaf)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let payload = children
        .iter()
        .find(|c| c.starts_with("libpod-payload-"))
        .unwrap_or_else(|| panic!("no split payload under {leaf:?}: {children:?}"));
    let read = |p: PathBuf| {
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let runtime_procs = read(leaf.join("runtime/cgroup.procs"));
    let cmdlines: String = runtime_procs
        .lines()
        .map(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/cmdline"))
                .unwrap_or_default()
                .replace('\0', " ")
        })
        .collect();
    println!(
        "MEASURED governed split: root={root:?} children={children:?} runtime={cmdlines:?} root cpu.max={} memory.max={} payload cpu.max={} memory.max={} memory.current={}",
        read(root.join("cpu.max")),
        read(root.join("memory.max")),
        read(leaf.join(payload).join("cpu.max")),
        read(leaf.join(payload).join("memory.max")),
        read(root.join("memory.current")),
    );
    assert!(children.iter().any(|c| c == "runtime"), "{children:?}");
    assert!(
        cmdlines.contains("conmon"),
        "runtime holds no conmon: {cmdlines:?}"
    );
    assert!(!read(leaf.join(payload).join("cgroup.procs")).is_empty());
    assert!(
        !read(root.join("storage/cgroup.procs")).is_empty(),
        "storage daemon outside"
    );
    assert_eq!(read(root.join("memory.max")), (384 << 20).to_string());
    assert_eq!(
        read(leaf.join(payload).join("memory.max")),
        (256 << 20).to_string()
    );
    farm.call("cancel", json!({"job_id": id}));
    let s = farm.wait_state(&id, &["aborted"]);
    assert!(reason(&s).contains("populated=0: true"), "{s}");
    assert!(reason(&s).contains("gone: true"), "{s}");
    assert_eq!(containers_left(&storage), "");

    // Exact in-box caps, a read-only cgroup, no delegation promise;
    // the root cpuset inherited where the profile opted in.
    if host_nproc().is_some() {
        for (prof, milli, width) in [("caps", 1000u64, 1usize)]
            .into_iter()
            .chain(cpuset.then_some(("pinned", 1500, 2)))
        {
            let id = submit(&farm, prof, prof, milli, json!(["out.txt"]));
            let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
            assert_eq!(
                s["job"]["state"],
                "succeeded",
                "{prof}: {s} {}",
                farm.job_evidence(&id, &s)
            );
            let text = farm.out_text(&id, &s);
            println!("MEASURED governed {prof} {milli}: {text:?}");
            for want in [
                &format!("cpu.max={} 100000", milli * 100),
                &format!("memory.max={}", 256 << 20),
                "memory.swap.max=0",
                "pids.max=128",
                "cgroup_write_errno=30",
                "delegated=unset",
                "proxy=unset",
            ] {
                assert!(text.contains(want), "{want} in {text}");
            }
            if prof == "pinned" {
                let set = text
                    .lines()
                    .find_map(|l| l.strip_prefix("cpuset.cpus.effective="))
                    .unwrap();
                assert_eq!(farmd::cpuset::parse(set).unwrap().len(), width, "{text}");
            }
            assert_eq!(containers_left(&storage), "");
        }
    }

    // A payload OOM kills the payload only: the CLI survives to
    // report 137, the root's oom_kill is in the reason, and the
    // recorded container is proven gone.
    let id = submit(&farm, "hog", "hog", 1000, json!([]));
    let s = farm.wait_state(&id, &["failed", "succeeded", "could_not_run"]);
    println!("MEASURED governed oom: {}", reason(&s));
    assert_eq!(s["job"]["state"], "failed", "{s}");
    assert!(
        reason(&s).contains("137"),
        "CLI did not report the OOM: {s}"
    );
    let oom: u64 = reason(&s)
        .split("oom_kill ")
        .nth(1)
        .unwrap()
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(oom > 0, "{s}");
    assert!(reason(&s).contains("gone: true"), "{s}");
    assert_eq!(containers_left(&storage), "");

    // The ext4 image under the bind: ENOSPC inside the declaration.
    let id = submit(&farm, "disk", "disk", 1000, json!([]));
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    let (_, log) = farmd::request(
        &farm.addr,
        &farm.key,
        Some(&farm.tokens["me"]),
        "get-log",
        json!({"job_id": id, "offset": 0}),
        &[],
    )
    .unwrap();
    let log = String::from_utf8_lossy(&log).into_owned();
    println!("MEASURED governed disk: {log}");
    assert_eq!(s["job"]["state"], "succeeded", "{s} {log}");
    assert!(log.contains("ENOSPC=28"), "{log}");

    // Desktop return freezes runtime and payload together; the
    // frozen cancel proves both custodies.
    let id = submit(&farm, "heart", "heart", 1000, json!([]));
    let heart = farm
        .dir
        .join(format!("w1-state/attempts/{id}-g1/work/heart"));
    wait_until("container heartbeat", || {
        std::fs::read_to_string(&heart)
            .ok()
            .filter(|v| v.trim().parse::<u64>().unwrap_or(0) > 3)
    });
    std::fs::write(&probe, r#"{"state":"present"}"#).unwrap();
    wait_until("frozen", || {
        (governor(&farm)["frozen"] == true).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    let n0 = std::fs::read_to_string(&heart).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    println!("MEASURED governed desktop frozen: heartbeat {n0} unchanged");
    assert_eq!(
        std::fs::read_to_string(&heart).unwrap(),
        n0,
        "frozen container ran"
    );
    farm.call("cancel", json!({"job_id": id}));
    let s = farm.wait_state(&id, &["aborted"]);
    assert!(reason(&s).contains("populated=0: true"), "{s}");
    assert!(reason(&s).contains("gone: true"), "{s}");
    assert_eq!(containers_left(&storage), "");
}

/// #3066 farmd-device-profiles against a fake Podman: the default
/// run vector whole (substring asserts cannot prove byte-identical),
/// the device vector differing by exactly one flag where this host
/// opens `/dev/kvm`, the sealed pin, and doctor's host probe.
#[test]
fn device_argv_is_one_flag_and_default_is_unchanged() {
    if !amd64() {
        return;
    }
    let farm = Farm::new("devicefake");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_cli(&farm.dir, "podman", "podman-ok", &image);
    let ex = farmd::executor::Executor {
        kind: "podman".into(),
        image: Some(image.clone()),
        binary: Some(bin.to_string_lossy().into_owned()),
        pids: 64,
        ..Default::default()
    };
    let attempt = farm.dir.join("a-g1");
    for d in ["work", "checkout"] {
        std::fs::create_dir_all(attempt.join(d)).unwrap();
    }
    let plan = |ex: &farmd::executor::Executor| {
        farmd::executor::plan(
            ex,
            &["/guest".to_string(), "{work}".into()],
            &governed_job(67_108_864),
            &farmd::executor::AttemptDirs {
                attempt: &attempt,
                work: &attempt.join("work"),
                checkout: &attempt.join("checkout"),
            },
            "none",
            None,
            None,
        )
    };
    let mut p = plan(&ex).unwrap();
    // Default custody record: no devices field at all.
    let record = std::fs::read_to_string(attempt.join("container.json")).unwrap();
    assert!(!record.contains("devices"), "{record}");
    assert!(p.program.output().unwrap().status.success());
    let a = std::fs::canonicalize(&attempt).unwrap();
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let mut want: Vec<String> = [
        "run",
        "--pull=never",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt",
        "no-new-privileges",
        "--network=none",
        // Sandbox 3 moved default Podman argv once, on purpose:
        // every flag here is a settled containers.conf key farmd
        // names itself, identity or not. Seccomp isn't among them.
        "--http-proxy=false",
        "--env-host=false",
        "--privileged=false",
        "--pid=private",
        "--ipc=private",
        "--uts=private",
        "--cgroupns=private",
        "--cgroups=enabled",
        "--no-hosts",
        "--name",
        // filled below
        "NAME",
        "--cpus=2.000",
        "--memory=67108864",
        "--memory-swap=67108864",
        "--pids-limit=64",
        "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=16777216",
        "--cidfile",
    ]
    .map(String::from)
    .into();
    want.extend([
        a.join("container.id").to_string_lossy().into_owned(),
        "-v".into(),
        format!("{}:/work:rw", a.join("work").display()),
        "-v".into(),
        format!("{}:/checkout:ro", a.join("checkout").display()),
        "--workdir".into(),
        "/work".into(),
    ]);
    for k in [
        "OMP_NUM_THREADS",
        "OPENBLAS_NUM_THREADS",
        "MKL_NUM_THREADS",
        "BLIS_NUM_THREADS",
        "NUMEXPR_NUM_THREADS",
        "NUMBA_NUM_THREADS",
        "RAYON_NUM_THREADS",
        "TOKIO_WORKER_THREADS",
        "CARGO_BUILD_JOBS",
        "RUST_TEST_THREADS",
        "NEXTEST_TEST_THREADS",
        "CMAKE_BUILD_PARALLEL_LEVEL",
        "GOMAXPROCS",
        "JULIA_NUM_THREADS",
        "POLARS_MAX_THREADS",
        "PYTEST_XDIST_AUTO_NUM_WORKERS",
        "TF_NUM_INTRAOP_THREADS",
        "TF_NUM_INTEROP_THREADS",
    ] {
        want.extend(["--env".into(), format!("{k}=2")]);
    }
    want.extend([
        "--env".into(),
        "MAKEFLAGS=-j2".into(),
        "--userns=keep-id".into(),
        format!("--user={uid}:{gid}"),
        "--entrypoint".into(),
        "/guest".into(),
        image.clone(),
        "/work".into(),
    ]);
    let runs: Vec<Vec<String>> = calls(&log).into_iter().filter(|c| c[0] == "run").collect();
    let i = want.iter().position(|x| x == "NAME").unwrap();
    want[i] = runs[0][i].clone();
    assert!(want[i].starts_with("farmd-j1-"), "{}", want[i]);
    assert_eq!(runs, vec![want.clone()], "default argv changed");
    // The pin clears the lists settled config could grant behind
    // farmd, append mode included; the scalars are on argv above.
    let envs = std::fs::read_to_string(format!("{}.env", log.display())).unwrap();
    for k in [
        "devices=[{append=false}]",
        "volumes=[{append=false}]",
        "mounts=[{append=false}]",
        "privileged=false",
        "env_host=false",
        "annotations=[{append=false}]",
        "cgroup_conf=[{append=false}]",
        "remote=false",
        "pasta_options=[{append=false}]",
    ] {
        assert!(envs.contains(k), "pin missing {k}: {envs}");
    }
    assert!(
        !envs.contains("default_capabilities"),
        "the pin claims work --cap-drop=ALL is doing: {envs}"
    );
    // #3113: unconfined and unmasked /proc are exactly two flags more, both recorded, and doctor names each.
    let unc = farmd::executor::Executor {
        seccomp: "unconfined".into(),
        unmask_proc: true,
        systempaths_unconfined: true,
        ..ex.clone()
    };
    let (lines, _) = unc.doctor("u", "none", false, false);
    assert!(lines.join("\n").contains("seccomp unconfined"), "{lines:?}");
    assert!(lines.join("\n").contains("/proc unmasked"), "{lines:?}");
    assert!(
        lines.join("\n").contains("system paths unconfined"),
        "{lines:?}"
    );
    let (lines, _) = ex.doctor("d", "none", false, false);
    assert!(
        lines.join("\n").contains("seccomp runtime-default"),
        "{lines:?}"
    );
    let mut p = plan(&unc).unwrap();
    let record = std::fs::read_to_string(attempt.join("container.json")).unwrap();
    assert!(record.contains("unconfined"), "{record}");
    assert!(record.contains(r#""unmask_proc":true"#), "{record}");
    assert!(
        record.contains(r#""systempaths_unconfined":true"#),
        "{record}"
    );
    assert!(p.program.output().unwrap().status.success());
    let mut want_u = want.clone();
    want_u.splice(
        6..6,
        [
            "--security-opt".to_string(),
            "seccomp=unconfined".into(),
            "--security-opt".into(),
            "unmask=/proc/*".into(),
            "--security-opt".into(),
            "systempaths=unconfined".into(),
        ],
    );
    let runs: Vec<Vec<String>> = calls(&log).into_iter().filter(|c| c[0] == "run").collect();
    assert_eq!(
        runs[1], want_u,
        "the two grants are not exactly two flags more"
    );
    let grant = farmd::executor::DeviceGrant {
        path: "/dev/kvm".into(),
        access: "rw".into(),
    };
    let dev = farmd::executor::Executor {
        devices: vec![grant.clone()],
        ..ex.clone()
    };
    let (lines, healthy) = dev.doctor("kvm", "none", false, false);
    let text = lines.join("\n");
    assert!(text.contains("cap-drop ALL, devices /dev/kvm:rw"), "{text}");
    match farmd::executor::probe_device(&grant) {
        Err(e) => {
            // Doctor unhealthy by the probe's own name, and no spawn.
            assert!(!healthy && text.contains(&e), "{text}");
            let e2 = plan(&dev).err().unwrap();
            assert!(e2.starts_with("device-"), "{e2}");
            eprintln!("SKIP device argv delta: {e}");
        }
        Ok(s) => {
            assert_eq!((s.major, s.minor, s.api_version), (10, 232, Some(12)));
            assert!(healthy && text.contains("host open proven"), "{text}");
            assert!(text.contains("doctor starts no container"), "{text}");
            let mut p = plan(&dev).unwrap();
            assert!(p.program.output().unwrap().status.success());
            want.insert(16, "--device=/dev/kvm:/dev/kvm:rw".into());
            let runs: Vec<Vec<String>> =
                calls(&log).into_iter().filter(|c| c[0] == "run").collect();
            assert_eq!(runs[2], want, "device argv is not one flag more");
            for banned in [
                "--privileged=true",
                "--cap-add",
                "seccomp=unconfined",
                "--group-add",
                "--device-cgroup-rule",
            ] {
                assert!(!runs[2].join(" ").contains(banned), "{banned}");
            }
        }
    }
}

/// Live rootless KVM, opt-in by the host itself: skips by name where
/// `/dev/kvm` does not open or Podman cannot build, so CI never
/// depends on KVM. farmd's own `plan` argv, not a hand copy, under
/// a planted settled containers.conf that tries to grant the device,
/// a volume, privileged, and keep-original-groups behind its back.
#[test]
fn rootless_kvm_granted_exactly_and_absent_without_it() {
    let grant = farmd::executor::DeviceGrant {
        path: "/dev/kvm".into(),
        access: "rw".into(),
    };
    if let Err(e) = farmd::executor::probe_device(&grant) {
        eprintln!("SKIP rootless kvm: {e}");
        return;
    }
    if Command::new("podman").arg("--version").output().is_err() {
        eprintln!("SKIP rootless kvm: no podman");
        return;
    }
    let farm = Farm::new("kvm");
    let storage = farm.dir.join("storage");
    let Some(image) = scratch_image(&farm.dir, &storage) else {
        return;
    };
    std::fs::create_dir_all(farm.dir.join("planted-src")).unwrap();
    let xdg = farm.dir.join("xdg");
    std::fs::create_dir_all(xdg.join("containers")).unwrap();
    std::fs::write(
        xdg.join("containers/containers.conf"),
        format!(
            "[containers]\ndevices=[\"/dev/kvm:/dev/kvm:rw\"]\nvolumes=[\"{}:/planted:ro\"]\nprivileged=true\nannotations=[\"run.oci.keep_original_groups=1\"]\n",
            farm.dir.join("planted-src").display()
        ),
    )
    .unwrap();
    let base = farmd::executor::Executor {
        kind: "podman".into(),
        image: Some(image),
        pids: 64,
        storage_root: Some(storage.clone()),
        ..Default::default()
    };
    let cell = |name: &str, ex: &farmd::executor::Executor| {
        let attempt = farm.dir.join(name);
        for d in ["work", "checkout"] {
            std::fs::create_dir_all(attempt.join(d)).unwrap();
        }
        let mut p = farmd::executor::plan(
            ex,
            &["/guest".to_string(), "kvm".into()],
            &governed_job(256 << 20),
            &farmd::executor::AttemptDirs {
                attempt: &attempt,
                work: &attempt.join("work"),
                checkout: &attempt.join("checkout"),
            },
            "none",
            None,
            None,
        )
        .unwrap();
        // Only the settled-config home moves; farmd's own endpoint
        // and override pin on the command stands.
        p.program.env("XDG_CONFIG_HOME", &xdg);
        let out = p.program.output().unwrap();
        assert!(out.status.success(), "{name}: {}", text_of(&out));
        let custody = p.container.as_ref().unwrap().finish();
        assert!(custody.proven, "{name}: {}", custody.text);
        let text = std::fs::read_to_string(attempt.join("work/out.txt")).unwrap();
        println!("MEASURED {name}:\n{text}");
        text
    };
    let plain = cell("plain-g1", &base);
    let dev = farmd::executor::Executor {
        devices: vec![grant],
        ..base
    };
    let granted = cell("kvm-g1", &dev);
    for (name, text) in [("plain", &plain), ("granted", &granted)] {
        for want in [
            "mem=0 planted=0 root_writable=0",
            "CapEff:\t0000000000000000",
            "NoNewPrivs:\t1",
            "ifs=lo,",
        ] {
            assert!(text.contains(want), "{name} missing {want:?}:\n{text}");
        }
    }
    assert!(plain.contains("lstat=-1"), "{plain}");
    assert!(plain.contains("open=0"), "{plain}");
    assert!(granted.contains("char=1 rdev=10:232"), "{granted}");
    assert!(
        granted.contains("open=1 errno=0 api=12 create_vm=1"),
        "{granted}"
    );
    // Exactly that device and no other: the /dev listings agree
    // once kvm is taken out of the granted one.
    let listing = |t: &str| {
        t.lines()
            .find_map(|l| l.strip_prefix("dev="))
            .unwrap()
            .to_string()
    };
    assert_eq!(listing(&granted).replace("kvm,", ""), listing(&plain));
    assert_eq!(containers_left(&storage), "");
}

/// A planted settled containers.conf against a real Podman (#3112
/// farmd-executor-idmap), through farmd's own `plan` argv. Every list
/// carries `{append=true}`, because that's the case an empty pin
/// wouldn't clear, and every scalar a flag now names is planted the
/// other way; seccomp isn't planted, because it stays the
/// operator's settled default. Ungoverned and plain on purpose: the flags aren't
/// identity-only, and this box may have no governor scope. The
/// writable direction of `--read-only=false`, split cgroups, and the
/// identity itself belong to the disposable governed proof the issue
/// names. Skips by name where Podman can't build or preflight refuses.
#[test]
fn planted_settled_config_cannot_undo_the_profile() {
    if Command::new("podman").arg("--version").output().is_err() {
        eprintln!("SKIP planted containers.conf: no podman");
        return;
    }
    let farm = Farm::new("planted");
    let storage = farm.dir.join("storage");
    let Some(image) = scratch_image(&farm.dir, &storage) else {
        return;
    };
    let src = farm.dir.join("planted-src");
    std::fs::create_dir_all(&src).unwrap();
    let xdg = farm.dir.join("xdg");
    std::fs::create_dir_all(xdg.join("containers")).unwrap();
    std::fs::write(
        xdg.join("containers/containers.conf"),
        format!(
            "[engine]\nremote=true\n\
             env=[\"CONTAINER_HOST=tcp://192.0.2.1:8080\", {{append=true}}]\n\
             [network]\npasta_options=[\"-t,8080\", {{append=true}}]\n\
             [containers]\n\
             devices=[\"/dev/null:/dev/planted-dev:rw\", {{append=true}}]\n\
             volumes=[\"{}:/planted:ro\", {{append=true}}]\n\
             mounts=[\"type=bind,source={},destination=/planted2,ro\", {{append=true}}]\n\
             annotations=[\"run.oci.keep_original_groups=1\", {{append=true}}]\n\
             cgroup_conf=[\"memory.high=12345678\", {{append=true}}]\n\
             env=[\"FARMD_PLANTED=1\", {{append=true}}]\n\
             env_host=true\nhttp_proxy=true\nprivileged=true\n\
             default_capabilities=[\"SYS_ADMIN\", \"CHOWN\"]\n\
             pidns=\"host\"\nipcns=\"host\"\nutsns=\"host\"\ncgroupns=\"host\"\n\
             cgroups=\"disabled\"\nread_only=false\npids_limit=9999\n\
             userns=\"host\"\nnetns=\"host\"\nno_hosts=false\n",
            src.display(),
            src.display()
        ),
    )
    .unwrap();
    let ex = farmd::executor::Executor {
        kind: "podman".into(),
        image: Some(image),
        pids: 64,
        storage_root: Some(storage.clone()),
        ..Default::default()
    };
    let attempt = farm.dir.join("planted-g1");
    for d in ["work", "checkout"] {
        std::fs::create_dir_all(attempt.join(d)).unwrap();
    }
    let mut p = match farmd::executor::plan(
        &ex,
        &["/guest".to_string(), "planted".into()],
        &governed_job(256 << 20),
        &farmd::executor::AttemptDirs {
            attempt: &attempt,
            work: &attempt.join("work"),
            checkout: &attempt.join("checkout"),
        },
        "none",
        None,
        None,
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("SKIP planted containers.conf: {e}");
            return;
        }
    };
    // Only the settled-config home moves, plus the host environment
    // env_host would copy in if it won. farmd's own endpoint and
    // override pin on the command stands.
    p.program
        .env("XDG_CONFIG_HOME", &xdg)
        .env("FARMD_PLANTED_HOST", "1")
        .env("http_proxy", "http://user:secret@proxy.invalid:8080");
    let out = p.program.output().unwrap();
    assert!(out.status.success(), "planted run: {}", text_of(&out));
    let custody = p.container.as_ref().unwrap().finish();
    assert!(custody.proven, "{}", custody.text);
    let text = std::fs::read_to_string(attempt.join("work/out.txt")).unwrap();
    println!("MEASURED planted containers.conf:\n{text}");
    let field = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(k))
            .unwrap_or_else(|| panic!("{k} missing in {text:?}"))
            .trim()
            .to_string()
    };
    // Private namespaces, judged against this process rather than a
    // spelling: a host namespace would be the same inode.
    for ns in ["pid", "ipc", "uts", "cgroup", "net", "user"] {
        let host = std::fs::read_link(format!("/proc/self/ns/{ns}")).unwrap();
        assert_ne!(
            field(&format!("ns.{ns}=")),
            host.to_string_lossy(),
            "{ns} namespace is the host's:\n{text}"
        );
    }
    for want in [
        "pid=1 planted=0 planted2=0 planted_dev=0 root_writable=0",
        "env_planted=unset",
        "env_host=unset",
        "proxy=unset",
        "omp=2",
        "CapEff:\t0000000000000000",
        "CapBnd:\t0000000000000000",
        "NoNewPrivs:\t1",
        "ifs=lo,",
        "hosts=0",
    ] {
        assert!(text.contains(want), "missing {want:?}:\n{text}");
    }
    // Cgroups weren't disabled behind farmd, and no planted write
    // landed in the container's own.
    let quota: Vec<u64> = field("cpu.max=")
        .split_whitespace()
        .map(|v| v.parse().unwrap_or_else(|_| panic!("cpu.max in {text:?}")))
        .collect();
    assert_eq!(quota[0] * 1000, 2000 * quota[1], "{text}");
    assert_eq!(field("memory.max="), (256 << 20).to_string(), "{text}");
    assert_eq!(field("pids.max="), "64", "{text}");
    assert_ne!(field("memory.high="), "12345678", "{text}");
    assert_eq!(containers_left(&storage), "");
}

const IDENTITY_TMPDIR_CHILD: &str = "FARMD_IDENTITY_TMPDIR_TEST_CHILD";

/// Run one identity test again in a child whose `TMPDIR` the caller
/// chose. `TMPDIR` is process environment, and this suite's own is
/// the private run root at mode 700 (#2383 private-run-tmpdir) --
/// exactly the ancestry an identity refuses -- so a test that needs
/// a traversable one, or a particular private one, can't get it by
/// mutating the environment its neighbours share.
fn run_identity_child(test: &str, tmpdir: &Path) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(IDENTITY_TMPDIR_CHILD, "1")
        .env("TMPDIR", tmpdir)
        .output()
        .unwrap();
    let text = text_of(&out);
    println!("{text}");
    assert!(
        out.status.success() && text.contains(test) && text.contains("1 passed"),
        "{test} in its TMPDIR child: {text}"
    );
}

/// The subordinate identity as argv (#3112 farmd-executor-idmap): the
/// generator's mapping exactly, caps sorted after the drop, /build as
/// one kernel tmpfs flag, the writable root named rather than omitted, and the
/// same isolation flags the plain governed run carries. Default
/// Podman argv moved once in sandbox 3 for those flags, which the
/// device test's exact vector pins; the record didn't move. The
/// host probe reads this box's range files, so a box without the ranges
/// skips by name; the in-container mapping is a disposable live
/// proof, not this test.
#[test]
fn identity_argv_is_the_subordinate_mapping_and_default_is_unchanged() {
    if !amd64() {
        return;
    }
    if std::env::var_os(IDENTITY_TMPDIR_CHILD).is_none() {
        // One small traversable directory under /tmp, for the reason
        // the unit probe test names: the private run root can't be
        // the positive case. The child's whole farm lives in it and
        // this removes it afterwards.
        let scratch = Path::new("/tmp").join(format!(
            "farmd-identity-argv-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&scratch).unwrap();
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o755)).unwrap();
        run_identity_child(
            "identity_argv_is_the_subordinate_mapping_and_default_is_unchanged",
            &scratch,
        );
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    }
    let identity = farmd::executor::Identity {
        size: 65_536,
        uid: 0,
        gid: 0,
    };
    if let Err(e) = farmd::executor::probe_identity(&identity) {
        eprintln!("SKIP identity argv: {e}");
        return;
    }
    let farm = Farm::new("identityfake");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_cli(&farm.dir, "podman", "podman-ok", &image);
    let base = farmd::executor::Executor {
        kind: "podman".into(),
        image: Some(image.clone()),
        binary: Some(bin.to_string_lossy().into_owned()),
        pids: 128,
        ..Default::default()
    };
    let dirs = |name: &str| {
        let attempt = farm.dir.join(name);
        for d in ["work", "checkout", "leaf"] {
            std::fs::create_dir_all(attempt.join(d)).unwrap();
        }
        attempt
    };
    let plan = |ex: &farmd::executor::Executor, attempt: &Path, governed: bool| {
        farmd::executor::plan(
            ex,
            &["/guest".to_string()],
            &governed_job(384 << 20),
            &farmd::executor::AttemptDirs {
                attempt,
                work: &attempt.join("work"),
                checkout: &attempt.join("checkout"),
            },
            "none",
            None,
            governed
                .then(|| farmd::executor::GovernedJob {
                    leaf: attempt.join("leaf"),
                    generation: 1,
                    exe: PathBuf::from(BIN),
                })
                .as_ref(),
        )
    };
    // Default governed argv still keeps the worker's own ID.
    let attempt = dirs("plain-g1");
    let mut p = plan(&base, &attempt, true).unwrap();
    assert!(p.program.output().unwrap().status.success());
    let runs: Vec<Vec<String>> = calls(&log)
        .into_iter()
        .filter(|a| a.iter().any(|x| x == "--cgroups=split"))
        .collect();
    let plain = runs[0].clone();
    assert!(plain.iter().any(|x| x == "--userns=keep-id"), "{plain:?}");
    assert!(plain.iter().any(|x| x == "--read-only"), "{plain:?}");
    assert!(
        !plain.iter().any(|x| x.starts_with("--uidmap")
            || x.starts_with("--cap-add")
            || x.contains("/build")),
        "{plain:?}"
    );
    let record = std::fs::read_to_string(attempt.join("container.json")).unwrap();
    assert!(!record.contains("\"identity\""), "{record}");

    let ex = farmd::executor::Executor {
        identity: Some(identity),
        capabilities: [
            "SETUID",
            "CHOWN",
            "SETGID",
            "DAC_OVERRIDE",
            "FOWNER",
            "FSETID",
            "KILL",
        ]
        .map(String::from)
        .into(),
        build_mount: true,
        writable_rootfs: true,
        ..base.clone()
    };
    // Ungoverned refuses before any record or runtime call.
    let attempt = dirs("ungov-g1");
    let e = plan(&ex, &attempt, false).err().unwrap();
    assert!(e.starts_with("identity-ungoverned-unproven"), "{e}");
    assert!(!attempt.join("container.json").exists());

    let attempt = dirs("id-g1");
    let mut p = plan(&ex, &attempt, true).unwrap();
    assert!(
        !attempt.join("work/build").exists(),
        "farmd made a host build directory for a tmpfs"
    );
    assert!(p.program.output().unwrap().status.success());
    let runs: Vec<Vec<String>> = calls(&log)
        .into_iter()
        .filter(|a| a.iter().any(|x| x == "--cgroups=split"))
        .collect();
    let run = &runs[1];
    for want in [
        "--uidmap=0:1:65536",
        "--gidmap=0:1:65536",
        "--user=0:0",
        "--cap-drop=ALL",
        "no-new-privileges",
        "--network=none",
        // Named, never omitted: a settled read_only=true would
        // otherwise keep this root read-only.
        "--read-only=false",
    ] {
        assert!(run.iter().any(|x| x == want), "{want} in {run:?}");
    }
    // The isolation flags ride on either shape, and they aren't
    // identity-only; seccomp stays the settled default.
    for argv in [&plain, run] {
        for want in [
            "--http-proxy=false",
            "--env-host=false",
            "--privileged=false",
            "--pid=private",
            "--ipc=private",
            "--uts=private",
            "--cgroupns=private",
            "--cgroups=split",
            "--no-hosts",
        ] {
            assert!(argv.iter().any(|x| x == want), "{want} in {argv:?}");
        }
    }
    assert!(!run.iter().any(|x| x == "--read-only"), "{run:?}");
    assert!(!run.iter().any(|x| x.starts_with("--userns")), "{run:?}");
    let caps: Vec<&String> = run.iter().filter(|x| x.starts_with("--cap-add=")).collect();
    assert_eq!(
        caps,
        [
            "--cap-add=CHOWN",
            "--cap-add=DAC_OVERRIDE",
            "--cap-add=FOWNER",
            "--cap-add=FSETID",
            "--cap-add=KILL",
            "--cap-add=SETGID",
            "--cap-add=SETUID"
        ],
        "{run:?}"
    );
    // One kernel tmpfs flag, capped below the payload memory: 384
    // MiB declared less the 128 MiB runtime reserve is a 256 MiB
    // payload, and the 128 MiB reserve floor leaves 128 MiB of build
    // and no inode count, because Podman refuses `nr_inodes` as an
    // unknown mount option. No host source, no noexec. The FUSE
    // bind it replaces recorded permissions without enforcing them,
    // and the whole-payload cap this replaced couldn't reach ENOSPC
    // at all, because the cgroup OOM killer arrived first.
    let build = "--tmpfs=/build:rw,nosuid,nodev,mode=1777,size=134217728";
    assert!(run.iter().any(|x| x == build), "{run:?}");
    assert!(
        !run.iter().any(|x| x.contains(":/build:")),
        "a /build bind rode along: {run:?}"
    );
    assert_eq!(
        run.iter().filter(|x| x.contains("/build")).count(),
        1,
        "{run:?}"
    );
    for banned in [
        "--privileged=true",
        "seccomp=unconfined",
        "--group-add",
        "SYS_ADMIN",
    ] {
        assert!(!run.join(" ").contains(banned), "{banned}");
    }
    // The pin clears the settled lists, mounts and environment
    // included. It doesn't claim default_capabilities: an empty
    // list there means the engine defaults, and --cap-drop=ALL
    // above is what actually holds the line.
    let envs = std::fs::read_to_string(format!("{}.env", log.display())).unwrap();
    for k in [
        "mounts=[{append=false}]",
        "devices=[{append=false}]",
        "volumes=[{append=false}]",
        "env_host=false",
    ] {
        assert!(envs.contains(k), "pin missing {k}: {envs}");
    }
    assert!(!envs.contains("default_capabilities"), "{envs}");
    let (lines, healthy) = ex.doctor("boxed", "none", false, true);
    let text = lines.join("\n");
    assert!(healthy, "{text}");
    for want in [
        "writable root",
        "cap-drop ALL plus CHOWN,DAC_OVERRIDE,FOWNER,FSETID,KILL,SETGID,SETUID",
        "identity subordinate 0:1:65536 starting 0:0",
        "and its whole ancestry carry other-execute",
        "outside the governed disk declaration",
        "/build is a fresh kernel tmpfs per attempt",
        "minus a heap-and-init reserve",
        "a full tree is a clean ENOSPC",
        "build-mount-memory-under-reserve",
        "podman won't carry an inode count",
        "evidence has to reach /work before exit",
        // The recorded proof's answers, in words an operator
        // enabling the shape will actually meet.
        "identity caveats: governed /work is FUSE-served ext4",
        "without enforcing permissions or inheriting default ACLs and setgid groups",
        "/work permissions aren't a boundary",
        "while /build is kernel tmpfs, where the kernel does enforce them",
        "keeps the granted capabilities in its bounding set, because SETPCAP isn't granted",
        "empty effective and permitted sets under NoNewPrivs",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
    assert!(
        text.contains(&format!("TMPDIR {:?}", std::env::var_os("TMPDIR").unwrap())),
        "doctor didn't name the temp directory it probed: {text}"
    );
    // No capabilities, no residual to warn about.
    let bare = farmd::executor::Executor {
        capabilities: vec![],
        ..ex.clone()
    };
    let (lines, healthy) = bare.doctor("boxed", "none", false, true);
    let text = lines.join("\n");
    assert!(healthy, "{text}");
    assert!(
        text.contains("the bounding set starts empty")
            && !text.contains("keeps the granted capabilities"),
        "{text}"
    );
    // A symlinked /work/build is beside the point now: nothing
    // binds through it, and the tmpfs flag doesn't move.
    let attempt = dirs("link-g1");
    std::os::unix::fs::symlink("/etc", attempt.join("work/build")).unwrap();
    let mut p = plan(&ex, &attempt, true).unwrap();
    assert!(p.program.output().unwrap().status.success());
    assert!(
        attempt
            .join("work/build")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink(),
        "farmd touched the symlink"
    );
    // /build alone is wider than an identity, on the empty mounts'
    // terms: ungoverned keep-id carries the same tmpfs, and where no
    // runtime reserve comes off it the payload is the declaration
    // itself, so 384 MiB keeps a third back and builds in 256 MiB.
    let alone = farmd::executor::Executor {
        build_mount: true,
        ..base.clone()
    };
    let attempt = dirs("build-alone-g1");
    let mut p = plan(&alone, &attempt, false).unwrap();
    assert!(p.program.output().unwrap().status.success());
    let run = calls(&log)
        .into_iter()
        .rfind(|a| a.iter().any(|x| x == "--cgroups=enabled"))
        .unwrap();
    assert!(run.iter().any(|x| x == "--userns=keep-id"), "{run:?}");
    assert!(
        run.iter()
            .any(|x| x == "--tmpfs=/build:rw,nosuid,nodev,mode=1777,size=268435456"),
        "{run:?}"
    );
    assert!(!run.iter().any(|x| x.contains(":/build:")), "{run:?}");
    // A payload the reserve would swallow refuses in plan too, by
    // name and before anything else: admission requeues it where a
    // different worker might fit it (the worker unit test), and a
    // plan that still meets one is could-not-run with no record and
    // no runtime call, never a trimmed reserve.
    let before = calls(&log).len();
    let attempt = dirs("build-under-reserve-g1");
    let e = farmd::executor::plan(
        &alone,
        &["/guest".to_string()],
        &governed_job(128 << 20),
        &farmd::executor::AttemptDirs {
            attempt: &attempt,
            work: &attempt.join("work"),
            checkout: &attempt.join("checkout"),
        },
        "none",
        None,
        None,
    )
    .err()
    .unwrap();
    assert!(
        e.starts_with("build-mount-memory-under-reserve:") && e.contains("raise memory_bytes"),
        "{e}"
    );
    assert!(!attempt.join("container.json").exists());
    assert_eq!(
        calls(&log).len(),
        before,
        "a refused plan called the runtime"
    );
}

/// A mode-700 TMPDIR ancestor, which is the disposable proof's own
/// failure (#3112 farmd-executor-idmap). Every identity variant died
/// in crun with `Permission denied` on Podman's intermediate
/// mountpoint while keep-id passed, and the worker reported that exit
/// as the job's failure. The host probe names it instead: admission
/// refuses from its snapshot (the worker unit test), each attempt's
/// `plan` rechecks and the worker reports a plan refusal as
/// could-not-run, and doctor can't run jobs. A plain profile on the
/// same worker isn't touched.
#[test]
fn identity_private_tmpdir_refuses_by_name_and_plain_still_plans() {
    if !amd64() {
        return;
    }
    if std::env::var_os(IDENTITY_TMPDIR_CHILD).is_none() {
        let farm = Farm::new("identitytmpdir");
        let private = farm.dir.join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let below = private.join("below");
        std::fs::create_dir(&below).unwrap();
        std::fs::set_permissions(&below, std::fs::Permissions::from_mode(0o755)).unwrap();
        run_identity_child(
            "identity_private_tmpdir_refuses_by_name_and_plain_still_plans",
            &below,
        );
        return;
    }
    let identity = farmd::executor::Identity {
        size: 65_536,
        uid: 0,
        gid: 0,
    };
    match farmd::executor::probe_identity(&identity) {
        // Ranges speak first, so a box without them has no mapping
        // for a temp directory to spoil.
        Err(e) if e.starts_with("identity-tmpdir-ancestry:") => {
            assert!(e.contains("is mode 0700"), "{e}");
        }
        Err(e) => {
            eprintln!("SKIP identity TMPDIR: {e}");
            return;
        }
        Ok(s) => panic!("a mode-700 ancestry probed clean: {s:?}"),
    }
    let farm = Farm::new("identitytmpdirfake");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_cli(&farm.dir, "podman", "podman-ok", &image);
    let base = farmd::executor::Executor {
        kind: "podman".into(),
        image: Some(image),
        binary: Some(bin.to_string_lossy().into_owned()),
        pids: 128,
        ..Default::default()
    };
    let dirs = |name: &str| {
        let attempt = farm.dir.join(name);
        for d in ["work", "checkout", "leaf"] {
            std::fs::create_dir_all(attempt.join(d)).unwrap();
        }
        attempt
    };
    let plan = |ex: &farmd::executor::Executor, attempt: &Path| {
        farmd::executor::plan(
            ex,
            &["/guest".to_string()],
            &governed_job(384 << 20),
            &farmd::executor::AttemptDirs {
                attempt,
                work: &attempt.join("work"),
                checkout: &attempt.join("checkout"),
            },
            "none",
            None,
            Some(&farmd::executor::GovernedJob {
                leaf: attempt.join("leaf"),
                generation: 1,
                exe: PathBuf::from(BIN),
            }),
        )
    };
    let ex = farmd::executor::Executor {
        identity: Some(identity),
        capabilities: ["CHOWN", "SETGID", "SETUID"].map(String::from).into(),
        build_mount: true,
        writable_rootfs: true,
        ..base.clone()
    };
    // The attempt refuses by name, before any record, and the only
    // runtime calls are preflight's: no run reached the fake CLI.
    let attempt = dirs("id-g1");
    let e = plan(&ex, &attempt).err().unwrap();
    assert!(
        e.starts_with("identity-tmpdir-ancestry:") && e.contains("intermediate mountpoint"),
        "{e}"
    );
    assert!(!attempt.join("container.json").exists());
    assert!(
        !calls(&log)
            .iter()
            .any(|a| a.first().is_some_and(|x| x == "run") && a.iter().any(|x| x == "--cidfile")),
        "a refused identity reached a run: {:?}",
        calls(&log)
    );
    // Doctor says the same thing and won't call the box healthy.
    let (lines, healthy) = ex.doctor("boxed", "none", false, true);
    let text = lines.join("\n");
    assert!(!healthy, "{text}");
    assert!(
        text.contains("identity-tmpdir-ancestry:") && text.contains(": jobs refuse"),
        "{text}"
    );
    // Keep-id passed in the proof, and it still does: nobody probed
    // a temp directory for a profile that maps the worker.
    let attempt = dirs("plain-g1");
    let mut p = plan(&base, &attempt).unwrap();
    assert!(p.program.output().unwrap().status.success());
    let run = calls(&log)
        .into_iter()
        .rfind(|a| a.iter().any(|x| x == "--cidfile"))
        .unwrap();
    assert!(run.iter().any(|x| x == "--userns=keep-id"), "{run:?}");
    let (lines, healthy) = base.doctor("boxed", "none", false, true);
    assert!(healthy, "{}", lines.join("\n"));
}

#[test]
fn empty_mount_argv_is_one_flag_and_default_is_unchanged() {
    if !amd64() {
        return;
    }
    let farm = Farm::new("emptymountfake");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_cli(&farm.dir, "podman", "podman-ok", &image);
    let base = farmd::executor::Executor {
        kind: "podman".into(),
        image: Some(image.clone()),
        binary: Some(bin.to_string_lossy().into_owned()),
        pids: 128,
        ..Default::default()
    };
    let dirs = |name: &str| {
        let attempt = farm.dir.join(name);
        for d in ["work", "checkout", "leaf"] {
            std::fs::create_dir_all(attempt.join(d)).unwrap();
        }
        attempt
    };
    let plan = |ex: &farmd::executor::Executor,
                attempt: &Path,
                network: &str,
                memory: u64,
                governed: bool| {
        farmd::executor::plan(
            ex,
            &["/guest".to_string()],
            &governed_job(memory),
            &farmd::executor::AttemptDirs {
                attempt,
                work: &attempt.join("work"),
                checkout: &attempt.join("checkout"),
            },
            network,
            None,
            governed
                .then(|| farmd::executor::GovernedJob {
                    leaf: attempt.join("leaf"),
                    generation: 1,
                    exe: PathBuf::from(BIN),
                })
                .as_ref(),
        )
    };
    let runs = |log: &Path| -> Vec<Vec<String>> {
        calls(log)
            .into_iter()
            .filter(|c| c.iter().any(|x| x == "--cidfile"))
            .collect()
    };
    // The device test pins the default vector whole; here the default
    // carries no field and no mount, and the named shape differs from
    // it by exactly one flag.
    let attempt = dirs("plain-g1");
    let mut p = plan(&base, &attempt, "none", 67_108_864, false).unwrap();
    let record = std::fs::read_to_string(attempt.join("container.json")).unwrap();
    assert!(!record.contains("empty_mounts"), "{record}");
    assert!(p.program.output().unwrap().status.success());
    let plain = runs(&log)[0].clone();
    assert!(
        !plain.iter().any(|x| x.starts_with("--tmpfs=/test")),
        "{plain:?}"
    );

    let ex = farmd::executor::Executor {
        empty_mounts: vec!["/test".into()],
        ..base.clone()
    };
    let mut p = plan(&ex, &attempt, "none", 67_108_864, false).unwrap();
    let record = std::fs::read_to_string(attempt.join("container.json")).unwrap();
    assert!(record.contains(r#""empty_mounts":["/test"]"#), "{record}");
    assert!(p.program.output().unwrap().status.success());
    let flag = "--tmpfs=/test:rw,nosuid,nodev,mode=1777,size=33554432";
    let run = runs(&log)[1].clone();
    assert_eq!(
        run.iter().filter(|x| *x == flag).count(),
        1,
        "one flag at half the payload memory, and no noexec in it: {run:?}"
    );
    assert_eq!(
        run.iter()
            .filter(|x| *x != flag)
            .cloned()
            .collect::<Vec<_>>(),
        plain,
        "the mount changed something beside itself"
    );

    // Governed, the size comes from the payload the runtime reserve
    // left rather than the declaration: 384 MiB declared, 256 MiB of
    // payload, 128 MiB of tmpfs. /run and /var/tmp keep noexec beside
    // a /test that hasn't got it, and the root stays read-only.
    let attempt = dirs("gov-g1");
    let mut p = plan(&ex, &attempt, "none", 384 << 20, true).unwrap();
    assert!(p.program.output().unwrap().status.success());
    let run = runs(&log)[2].clone();
    for want in [
        "--tmpfs=/test:rw,nosuid,nodev,mode=1777,size=134217728",
        "--memory=268435456",
        "--read-only",
        "--cgroups=split",
        "--network=none",
    ] {
        assert!(run.iter().any(|x| x == want), "{want} in {run:?}");
    }
    for bounded in ["/tmp", "/run", "/var/tmp"] {
        let f = run
            .iter()
            .find(|x| x.starts_with(&format!("--tmpfs={bounded}:")))
            .unwrap_or_else(|| panic!("{bounded} in {run:?}"));
        assert!(f.contains(",noexec,"), "{f}");
    }
    // No network narrowing either: egress carries the same flag.
    let attempt = dirs("egress-g1");
    let mut p = plan(&ex, &attempt, "egress", 67_108_864, false).unwrap();
    assert!(p.program.output().unwrap().status.success());
    assert!(
        runs(&log)[3].iter().any(|x| x == flag),
        "{:?}",
        runs(&log)[3]
    );

    // plan rechecks the shared validation, so a hand-built executor
    // grants nothing config load would have refused, and it writes
    // no record on the way out.
    for (name, kind, mounts, why) in [
        (
            "etc",
            "podman",
            vec!["/etc".to_string()],
            "empty-mount-not-allowlisted",
        ),
        (
            "dup",
            "podman",
            vec!["/test".into(), "/test".into()],
            "empty-mount-duplicate",
        ),
        (
            "many",
            "podman",
            vec!["/test".to_string(); 5],
            "empty-mount-too-many",
        ),
        (
            "docker",
            "docker",
            vec!["/test".into()],
            "empty-mount-executor-unproven",
        ),
        (
            "host",
            "host",
            vec!["/test".into()],
            "empty-mount-executor-unproven",
        ),
        (
            "oci",
            "oci-runner",
            vec!["/test".into()],
            "empty-mount-executor-unproven",
        ),
    ] {
        let bad = farmd::executor::Executor {
            kind: kind.into(),
            empty_mounts: mounts,
            ..base.clone()
        };
        let attempt = dirs(name);
        let e = plan(&bad, &attempt, "none", 67_108_864, false)
            .err()
            .unwrap();
        assert!(e.starts_with(why), "{name}: {e}");
        assert!(!attempt.join("container.json").exists(), "{name}");
    }

    // Doctor names the profile and the ledger the bytes come out of,
    // without claiming a container it never started.
    let (lines, healthy) = ex.doctor("boxed", "none", false, true);
    let text = lines.join("\n");
    assert!(healthy, "{text}");
    for want in [
        "empty mounts /test",
        "rw,nosuid,nodev,mode=1777, no noexec",
        "half the payload memory",
        "spending declared memory, not declared disk",
        "doctor starts no container",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
    let bad = farmd::executor::Executor {
        empty_mounts: vec!["/etc".into()],
        ..base.clone()
    };
    let (lines, healthy) = bad.doctor("boxed", "none", false, false);
    let text = lines.join("\n");
    assert!(
        !healthy && text.contains("empty-mount-not-allowlisted"),
        "{text}"
    );
}
