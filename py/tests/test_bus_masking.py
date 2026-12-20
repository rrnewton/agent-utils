import pytest
import os,socket,subprocess,sys
from pathlib import Path
SYSTEM_PATHS=["/run/dbus/system_bus_socket","/run/systemd/io.systemd.Manager"]
def test_masked_sockets_and_positive_control() -> None:
    if not all(Path(x).exists() for x in SYSTEM_PATHS): pytest.skip("no system sockets")
    import tempfile; tmp_path=Path(tempfile.mkdtemp(prefix="b",dir=os.environ.get("TMPDIR",".")))
    (tmp_path/"systemd").mkdir(); socks=[]
    names=["bus","systemd/private","systemd/io.systemd.Manager"]
    for x in names:
        s=socket.socket(socket.AF_UNIX);os.chdir(tmp_path);s.bind(x);s.listen();socks.append(s)
    # positive control
    for x in names:
        s=socket.socket(socket.AF_UNIX);s.connect(x);s.close()
    code=(f"import sys;sys.path.insert(0,{str(Path(__file__).parents[1])!r});"
      f"from dagrun.bus_masking import apply_mask;apply_mask({str(tmp_path)!r});import socket\n"
      f"for x in {names!r}:\n s=socket.socket(socket.AF_UNIX)\n try:s.connect({str(tmp_path)!r}+'/'+x);print('OPEN')\n except OSError:print('MASKED')")
    r=subprocess.run(["unshare","--user","--map-root-user","--mount","--propagation","slave",sys.executable,"-c",code],capture_output=True,text=True)
    assert r.returncode==0,r.stderr
    assert r.stdout.split()==["MASKED"]*3
def test_preflight_refusals() -> None:
    from dagrun.bus_masking import preflight,VERSION
    assert preflight({"DAGRUN_BUS_MASKING":"1","DAGRUN_DIRECT_CGROUP":"1"})
    assert preflight({"DAGRUN_BUS_MASKING":"1","XDG_RUNTIME_DIR":"/x"},True)
    assert preflight({"DAGRUN_BUS_MASKING":"1","XDG_RUNTIME_DIR":"/x"},expected=99)
    assert preflight({"DAGRUN_BUS_MASKING":"1","XDG_RUNTIME_DIR":"/x"}) is None
def test_scheduler_refuses_scratch_runtime(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    from dagrun import DagConfig,Step
    from dagrun.scheduler import run_dag_limited
    import tempfile
    root=Path(tempfile.mkdtemp(prefix="b",dir=os.environ.get("TMPDIR","."))); (root/"systemd").mkdir(); socks=[]
    for x in ["bus","systemd/private","systemd/io.systemd.Manager"]:
        s=socket.socket(socket.AF_UNIX);os.chdir(root);s.bind(x);s.listen();socks.append(s)
    out=tmp_path/"out"
    code=f"import ctypes,os,socket;libc=ctypes.CDLL(None);r=[]\nfor x in ['bus','systemd/private','systemd/io.systemd.Manager']:\n p={str(root)!r}+'/'+x;libc.umount2(os.fsencode(p),0);s=socket.socket(socket.AF_UNIX)\n try:s.connect(p);r.append('OPEN')\n except OSError:r.append('MASKED')\nopen({str(out)!r},'w').write(str(os.getuid())+' '+' '.join(r))"
    script=tmp_path/"a.py";script.write_text(code)
    monkeypatch.setenv("DAGRUN_BUS_MASKING","1");monkeypatch.setenv("XDG_RUNTIME_DIR",str(root))
    result=run_dag_limited(DagConfig(steps=(Step("g","m","",f"{sys.executable} {script}"),)),max_steps=1,max_cpus=1,verbosity=0,pid_namespaces=True)
    # Masking pins the real runtime; the wrapper fixture below carries
    # the unmount attack, since a scratch runtime can't reach it here.
    assert not result.ok and not out.exists()
    assert "bus-masking-placement-refused" in capsys.readouterr().err
def test_library_and_pin_refuse(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    from dagrun import DagConfig,Step
    from dagrun.scheduler import run_dag_limited
    out=tmp_path/"ran";monkeypatch.setenv("DAGRUN_BUS_MASKING","yes")
    r=run_dag_limited(DagConfig(steps=(Step("g","m","",f"touch {out}"),)),max_steps=1,max_cpus=1,verbosity=0)
    assert not r.ok and not out.exists()
def test_spawn_routes_refuse(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    from dagrun import DagConfig,Step
    from dagrun.scheduler import run_dag_limited
    for env in [{"DAGRUN_BUS_MASKING":"1"},{"DAGRUN_BUS_MASKING":"1","XDG_RUNTIME_DIR":"/nope"},{"DAGRUN_BUS_MASKING":"1","DAGRUN_DELEGATED_UNBOXED":"1"}]:
        monkeypatch.setattr(os,"environ",{**os.environ,**env})
        out=tmp_path/"ran"
        r=run_dag_limited(DagConfig(steps=(Step("g","m","",f"touch {out}"),)),max_steps=1,max_cpus=1,verbosity=0,pid_namespaces=True)
        assert not r.ok and not out.exists()
def test_init_sibling_import() -> None:
    """Drive the wrapper, because source spelling can't prove the mask ran."""
    import shlex
    import tempfile

    from dagrun.pid_namespace import PidNamespaceUnavailable
    from dagrun.capabilities import Lane
    from dagrun.pid_namespace import (
        StepEnvChannel,
        encode_step_env,
        preflight_pid_namespaces,
    )

    root = Path(tempfile.mkdtemp(prefix="b", dir=os.environ.get("TMPDIR", ".")))
    (root / "systemd").mkdir()
    names = ["bus", "systemd/private", "systemd/io.systemd.Manager"]
    socks: list[socket.socket] = []
    old_cwd = Path.cwd()
    try:
        os.chdir(root)
        for name in names:
            sock = socket.socket(socket.AF_UNIX)
            sock.bind(name)
            sock.listen()
            socks.append(sock)
    finally:
        os.chdir(old_cwd)
    if not all(Path(x).exists() for x in SYSTEM_PATHS):
        pytest.skip("host has no system manager sockets")
    try:
        wrapper = preflight_pid_namespaces(Lane.UNCONTAINED)
    except PidNamespaceUnavailable as unavailable:
        pytest.skip(f"pid namespaces unavailable: {unavailable.detail}")

    def run(masked: bool, paths: list[str], uid: str | None = None, gid: str | None = None) -> tuple[int, str, str]:
        channel = StepEnvChannel()
        assert channel.read_fd is not None
        env = {"PATH": os.environ["PATH"]}
        if masked:
            env.update(
                {
                    "DAGRUN_BUS_MASK_RUNTIME": str(root),
                    "DAGRUN_BUS_JOB_UID": uid or str(os.getuid()),
                    "DAGRUN_BUS_JOB_GID": gid or str(os.getgid()),
                }
            )
        code = (
            "import ctypes,os,socket; libc=ctypes.CDLL(None)\n"
            f"os.chdir({str(root)!r})\n"
            "print(os.getuid(),os.getgid())\n"
            f"for p in {paths!r}:\n"
            " libc.umount2(os.fsencode(p),0); s=socket.socket(socket.AF_UNIX)\n"
            " try:\n  s.connect(p); print('OPEN')\n"
            " except OSError: print('MASKED')\n"
        )
        argv = wrapper.argv(
            f"{sys.executable} -c {shlex.quote(code)}", channel.read_fd, masked
        )
        proc = subprocess.Popen(
            argv,
            env={},
            pass_fds=[channel.read_fd],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        channel.deliver(encode_step_env(env))
        try:
            stdout, stderr = proc.communicate(timeout=30)
        except subprocess.TimeoutExpired:
            proc.kill(); proc.wait(); raise
        return proc.returncode, stdout, stderr

    # The clean case must succeed, so a loader typo can't hide behind
    # "the socket didn't connect"; the step reports all five paths.
    rc, stdout, stderr = run(True, names + SYSTEM_PATHS)
    assert rc == 0, stderr
    assert stdout.split() == [str(os.getuid()),str(os.getgid())] + ["MASKED"] * 5
    # Positive control: those runtime sockets really were connectable.
    rc, stdout, stderr = run(False, names)
    assert rc == 0, stderr
    assert stdout.split()[2:] == ["OPEN"] * 3
    # A symlink leaf must refuse before the step runs. That catches a
    # swallowed mask failure, which the clean case alone wouldn't.
    (root / "bus").unlink()
    (root / "bus").symlink_to(root / "systemd/private")
    rc, stdout, stderr = run(True, names)
    assert rc == 1
    assert "bus-masking-alias:" in stderr
    assert stdout == ""
    for bad_uid in ("0", "4294967295", "9" * 5000):
        rc, stdout, stderr = run(True, names, uid=bad_uid)
        assert rc == 1 and "bus-masking-identity" in stderr and stdout == ""
    rc, stdout, stderr = run(True, names, gid="4294967295")
    assert rc == 1 and "bus-masking-identity" in stderr and stdout == ""

def _tree(root: Path) -> list[socket.socket]:
    socks = []
    for d in ("r/systemd", "s/dbus", "s/systemd", "d/dbus"):
        (root / d).mkdir(parents=True, exist_ok=True)
    old = Path.cwd()
    os.chdir(root)
    try:
        for x in ("r/bus","r/systemd/private","r/systemd/io.systemd.Manager",
                  "s/dbus/system_bus_socket","s/systemd/io.systemd.Manager",
                  "d/dbus/system_bus_socket"):
            s = socket.socket(socket.AF_UNIX); s.bind(x); s.listen(); socks.append(s)
    finally:
        os.chdir(old)
    return socks

def test_relevant_mounts(tmp_path: Path) -> None:
    """libpod and nesting pass; system binds, type, hardlinks refuse."""
    import tempfile
    root = Path(tempfile.mkdtemp(prefix="b", dir=os.environ.get("TMPDIR", ".")))
    socks = _tree(root)
    assert socks
    base = (
        f"import ctypes,os,sys,stat; sys.path.insert(0,{str(Path(__file__).parents[1])!r});"
        f"from dagrun.bus_masking import apply_mask; R={str(root)!r}; libc=ctypes.CDLL(None)\n"
        "def go(): apply_mask(R+'/r',(R+'/s/dbus/system_bus_socket',R+'/s/systemd/io.systemd.Manager'),R+'/s')\n"
    )
    cases = {
        "clean": ("os.makedirs(R+'/r/libpod',exist_ok=True); assert libc.mount(b'tmpfs',os.fsencode(R+'/r/libpod'),b'tmpfs',0,None)==0\n"
                  "go(); go()\n"
                  "print(' '.join('NULL' if stat.S_ISCHR(os.lstat(R+x).st_mode) else 'BAD' for x in ['/r/bus','/r/systemd/private','/r/systemd/io.systemd.Manager','/s/dbus/system_bus_socket','/s/systemd/io.systemd.Manager']))", "NULL NULL NULL NULL NULL"),
        "sysbind": ("assert libc.mount(os.fsencode(R+'/d/dbus'),os.fsencode(R+'/s/dbus'),None,4096,None)==0\n"
                    "try:\n go(); print('OPEN')\nexcept OSError as e: print(e.strerror)", "bus-masking-bind:"),
        "runbind": ("assert libc.mount(os.fsencode(R+'/d'),os.fsencode(R+'/r/systemd'),None,4096,None)==0\n"
                    "try:\n go(); print('OPEN')\nexcept OSError as e: print(e.strerror)", "bus-masking-bind:"),
        "basebind": ("assert libc.mount(os.fsencode(R+'/d'),os.fsencode(R+'/s'),None,4096,None)==0\n"
                    "try:\n go(); print('OPEN')\nexcept OSError as e: print(e.strerror)", "bus-masking-bind:"),
        "type": ("os.unlink(R+'/r/bus'); open(R+'/r/bus','w').write('x')\n"
                 "try:\n go(); print('OPEN')\nexcept OSError as e: print(e.strerror)", "bus-masking-type:"),
        "hardlink": ("os.link(R+'/r/bus',R+'/r/alias')\n"
                     "try:\n go(); print('OPEN')\nexcept OSError as e: print(e.strerror)", "bus-masking-alias:"),
    }
    for name, (body, want) in cases.items():
        r = subprocess.run(["unshare","--user","--map-root-user","--mount",
                            "--propagation","slave",sys.executable,"-c",base+body],
                           capture_output=True, text=True, timeout=30)
        assert want in r.stdout, (name, r.stdout, r.stderr)
        # restore bus for the next case if a case replaced it
        if name == "type":
            (root/"r/bus").unlink()
            old=Path.cwd(); os.chdir(root)
            s=socket.socket(socket.AF_UNIX); s.bind("r/bus"); s.listen(); socks.append(s)
            os.chdir(old)
    from dagrun.bus_masking import apply_mask
    with pytest.raises(OSError, match="bus-masking-runtime-absent"):
        apply_mask("")

def test_placement_clauses_singly(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    from dagrun import DagConfig, Runner, Step
    from dagrun.cgroup import NoopCgroups
    class Enabled(NoopCgroups):
        enabled = True
    real = f"/run/user/{os.getuid()}"
    cases: list[tuple[dict[str,str], bool, bool, str|None]] = [
        ({"XDG_RUNTIME_DIR": str(tmp_path)}, True, True, None),
        ({"XDG_RUNTIME_DIR": real}, False, True, None),
        ({"XDG_RUNTIME_DIR": real}, True, False, None),
        ({"XDG_RUNTIME_DIR": real}, True, True, "opted out"),
        ({"XDG_RUNTIME_DIR": real, "DAGRUN_DIRECT_CGROUP": "1"}, True, True, None),
        ({"XDG_RUNTIME_DIR": real, "DAGRUN_DELEGATED_UNBOXED": "1"}, True, True, None),
        ({"XDG_RUNTIME_DIR": real, "DAGRUN_BUS_MASKING": "yes"}, True, True, None),
    ]
    for extra, enabled, pidns, opt in cases:
        for k in list(os.environ):
            if k.startswith("DAGRUN_BUS") or k in ("DAGRUN_DIRECT_CGROUP","DAGRUN_DELEGATED_UNBOXED"):
                monkeypatch.delenv(k, raising=False)
        monkeypatch.setenv("DAGRUN_BUS_MASKING", "1")
        for k, v in extra.items():
            monkeypatch.setenv(k, v)
        out = tmp_path / "ran"
        step = Step("g","m","",f"touch {out}", pid_namespace_opt_out_reason=opt)
        cfg = DagConfig(steps=(step,))
        runner = Runner(cfg, max_steps=1, max_cpus=1,
                        cgroups=Enabled() if enabled else NoopCgroups(),
                        verbosity=0, pid_namespaces=pidns)
        assert runner.run() is False, extra
        assert not out.exists()
        assert "bus-masking-placement-refused" in capsys.readouterr().err, extra

def test_contained_scheduler_masks(
    tmp_path: Path, inherited_runner_authority_env: dict[str, str]
) -> None:
    """The production plumbing: a boxed CLI run masks, and exempt doesn't."""
    import json
    runtime = Path(f"/run/user/{os.getuid()}")
    paths = [str(runtime/x) for x in ("bus","systemd/private","systemd/io.systemd.Manager")] + SYSTEM_PATHS
    if not all(Path(x).exists() for x in paths):
        pytest.skip("host lacks the five manager sockets")
    probe = tmp_path / "probe.py"
    probe.write_text(
        "import ctypes,os,socket,stat,sys\n"
        "libc=ctypes.CDLL(None); out=[str(os.getuid()),str(os.getgid()),open('/proc/self/cgroup').read().strip()]\n"
        f"for p in {paths!r}:\n"
        " libc.umount2(os.fsencode(p),0)\n"
        " kind='NULL' if stat.S_ISCHR(os.lstat(p).st_mode) else 'SOCK' if stat.S_ISSOCK(os.lstat(p).st_mode) else 'BAD'\n"
        " if sys.argv[2]=='connect':\n"
        "  s=socket.socket(socket.AF_UNIX)\n"
        "  try:\n   s.connect(p); kind+='-OPEN'\n"
        "  except OSError as e: kind+=f'-{e.errno}'\n"
        " out.append(kind)\n"
        "open(sys.argv[1],'w').write(' '.join(out))\n"
    )
    steps = [
        {"group":"g","job":name,"cmd":f"{sys.executable} {probe} {tmp_path/name} {'connect' if name=='masked' else 'stat'}",
         "timeout":60,"cpu_timeout":600}
        for name in ("masked","exempt")
    ]
    dag = tmp_path / "dag.json"; dag.write_text(json.dumps({"steps":steps}))
    env = {k:v for k,v in os.environ.items() if not k.startswith("DAGRUN_DELEGATED") and k not in ("DAGRUN_IN_SCOPE","DAGRUN_SCOPE_UNIT","DAGRUN_OUTER_RUN")}
    env.update(inherited_runner_authority_env)
    if env.get("DAGRUN_DELEGATED_UNBOXED"):
        pytest.skip("parent validation is explicitly unboxed")
    env.update({"DAGRUN_BUS_MASKING":"1","DAGRUN_BUS_MASK_EXEMPT":"g.exempt",
                "XDG_RUNTIME_DIR":str(runtime),"DAGRUN_FORCE_SCOPE_ATTEMPT":"1",
                "DAGRUN_NO_STEP_LOGS":"1"})
    launcher = Path(__file__).resolve().parent.parent / "bin" / "dagrun"
    r = subprocess.run([sys.executable,str(launcher),"run","--dag",str(dag),
                        "--no-profile","--pid-namespaces","--max-cpus","1"],
                       capture_output=True,text=True,env=env,timeout=300)
    combined = r.stdout + r.stderr
    if r.returncode == 3 and "bus-masking" not in combined:
        pytest.skip(f"cgroup boxing unavailable here:\n{combined}")
    assert r.returncode == 0, combined
    assert "cgroup boxing ACTIVE" in combined, combined
    masked = (tmp_path/"masked").read_text().split()
    assert masked[:2] == [str(os.getuid()),str(os.getgid())]
    assert masked[2] != "0::/"
    assert masked[3:] == ["NULL-111"]*5, masked
    exempt = (tmp_path/"exempt").read_text().split()
    assert all(x.startswith("SOCK") for x in exempt[3:]), exempt

def test_path_and_mountinfo_refusals() -> None:
    from dagrun.bus_masking import _parse_mounts, apply_mask
    for bad in ("/run//user", "/run/../run", "/run/./user"):
        with pytest.raises(OSError, match="bus-masking-path:"):
            apply_mask(bad)
    for raw in (b"", b"1 0 0:1 / /x rw - tmpfs t rw\n", b"1 0 0:1 / / rw - tmpfs t rw\ngarbage\n", b"1 0 0:1 / / rw - tmpfs t rw\n1 0 / / rw - \n", b"1 0 0:1 / / rw - tmpfs t rw\n1 0 0:1 / - tmpfs t rw\n"):
        with pytest.raises(OSError, match="bus-masking-mountinfo"):
            _parse_mounts(raw)

def test_job_identity_matrix() -> None:
    from dagrun.pid_namespace_init import _valid_job_id
    for bad in (b"",b"0",b"4294967295",b"4294967296",b"+1",b"1x",b"00000000001",b"9"*5000):
        assert not _valid_job_id(bad, uid=True), bad
    for good in (b"1",b"1000000000",b"4294967294",b"0000000001"):
        assert _valid_job_id(good, uid=True) and _valid_job_id(good, uid=False)
    assert _valid_job_id(b"0", uid=False)
    assert not _valid_job_id(b"4294967295", uid=False)
