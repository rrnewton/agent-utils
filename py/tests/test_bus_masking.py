import os,socket,subprocess,sys
from pathlib import Path
def test_masked_sockets_and_positive_control():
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
def test_preflight_refusals():
    from dagrun.bus_masking import preflight,VERSION
    assert preflight({"DAGRUN_BUS_MASKING":"1","DAGRUN_DIRECT_CGROUP":"1"})
    assert preflight({"DAGRUN_BUS_MASKING":"1","XDG_RUNTIME_DIR":"/x"},True)
    assert preflight({"DAGRUN_BUS_MASKING":"1","XDG_RUNTIME_DIR":"/x"},expected=99)
    assert preflight({"DAGRUN_BUS_MASKING":"1","XDG_RUNTIME_DIR":"/x"}) is None
