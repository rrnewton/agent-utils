import pytest
import os,socket,subprocess,sys
from pathlib import Path
def test_masked_sockets_and_positive_control() -> None:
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
def test_bind_dummy_refuses(tmp_path: Path) -> None:
    code=f"import ctypes,os,sys;sys.path.insert(0,{str(Path(__file__).parents[1])!r});libc=ctypes.CDLL(None);os.makedirs({str(tmp_path/'d/systemd')!r},exist_ok=True);os.makedirs({str(tmp_path/'r/systemd')!r},exist_ok=True);libc.mount(os.fsencode({str(tmp_path/'d')!r}),os.fsencode({str(tmp_path/'r/systemd')!r}),None,4096,None)\nfrom dagrun.bus_masking import apply_mask\ntry:apply_mask({str(tmp_path/'r')!r});print('OPEN')\nexcept OSError as e:print(e)"
    r=subprocess.run(["unshare","--user","--map-root-user","--mount","--propagation","slave",sys.executable,"-c",code],capture_output=True,text=True)
    assert "bus-masking-bind" in r.stdout
def test_init_sibling_import() -> None:
    """Drive the wrapper, because source spelling can't prove the mask ran."""
    import shlex
    import tempfile

    from dagrun.bus_masking import SYSTEM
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
    wrapper = preflight_pid_namespaces(Lane.UNCONTAINED)

    def run(masked: bool, paths: list[str]) -> tuple[int, str, str]:
        channel = StepEnvChannel()
        assert channel.read_fd is not None
        env = {"PATH": os.environ["PATH"]}
        if masked:
            env.update(
                {
                    "DAGRUN_BUS_MASK_RUNTIME": str(root),
                    "DAGRUN_BUS_JOB_UID": str(os.getuid()),
                    "DAGRUN_BUS_JOB_GID": str(os.getgid()),
                }
            )
        code = (
            "import ctypes,os,socket; libc=ctypes.CDLL(None)\n"
            f"os.chdir({str(root)!r})\n"
            "print(os.getuid())\n"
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
        stdout, stderr = proc.communicate(timeout=30)
        return proc.returncode, stdout, stderr

    # The clean case must succeed, so a loader typo can't hide behind
    # "the socket didn't connect"; the step reports all five paths.
    rc, stdout, stderr = run(True, names + list(SYSTEM))
    assert rc == 0, stderr
    assert stdout.split() == [str(os.getuid())] + ["MASKED"] * 5
    # Positive control: those runtime sockets really were connectable.
    rc, stdout, stderr = run(False, names)
    assert rc == 0, stderr
    assert stdout.split()[1:] == ["OPEN"] * 3
    # A symlink leaf must refuse before the step runs. That catches a
    # swallowed mask failure, which the clean case alone wouldn't.
    (root / "bus").unlink()
    (root / "bus").symlink_to(root / "systemd/private")
    rc, stdout, stderr = run(True, names)
    assert rc == 1
    assert "bus-masking-refused" in stderr
    assert stdout == ""
