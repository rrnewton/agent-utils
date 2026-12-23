#!/usr/bin/env python3
"""Changed tool code must bump version + changelog (#3064 semver-enforcement).

Usage: check_tool_versions.py [--base REF | --self-test]
Base defaults to $VALIDATE_BASE, else the merge-base with origin/main; the help
used to promise a github/main fallback the code doesn't have (#3367 check-cli-help).
Code = component source prefixes excluding docs/tests/fixtures/changelogs/lockfiles;
manifests, build.rs and schemas count, because they can change the shipped tool. Trailer
`No-Version-Bump: <tool> <reason>` in range commits exempts, counted/printed.
--self-test judges fixtures in a temporary repository, so it takes no base.

Exit codes: 0 every changed tool bumped its version and changelog (or the
self-test passed), 1 the check failed (a tool didn't, or no base resolved),
2 a bad command line.
"""
from __future__ import annotations
import argparse, json, os, re, subprocess, sys, tempfile
from pathlib import Path
ROOT = Path(__file__).resolve().parent.parent
# tool: (manifests, changelog)
TOOLS: dict[str, tuple[list[str], str]] = {
 "agent-scratch": (["py/agent_scratch/pyproject.toml"], "common/docs/agent-scratch/CHANGELOG.md"),
 "agent-teams": (["rs/agent-teams/Cargo.toml"], "common/docs/agent-teams/CHANGELOG.md"),
 "agent-usage": (["rs/agent-usage/Cargo.toml"], "common/docs/agent-usage/CHANGELOG.md"),
 "agentctl": (["rs/agentctl/Cargo.toml","py/agentctl/pyproject.toml"], "common/docs/agentctl/CHANGELOG.md"),
 "change-classifier": (["rs/change-classifier/Cargo.toml"], "common/docs/change-classifier/CHANGELOG.md"),
 "dagrun": (["rs/dagrun/Cargo.toml","py/dagrun/pyproject.toml"], "common/docs/dagrun/CHANGELOG.md"),
 "dirsize": (["rs/dirsize/Cargo.toml"], "common/docs/dirsize/CHANGELOG.md"),
 "experiment-runner": (["py/parallel_experiment_runner/pyproject.toml"], "common/docs/parallel-experiment-runner/CHANGELOG.md"),
 "farmd": (["rs/farmd/Cargo.toml"], "common/docs/farmd/CHANGELOG.md"),
 "gh-paced": (["rs/gh-paced/Cargo.toml"], "common/docs/gh-paced/CHANGELOG.md"),
 "herdr-run": (["rs/herdr-run/Cargo.toml","py/herdr_run/pyproject.toml"], "common/docs/herdr-run/CHANGELOG.md"),
 "local-ci-hub": (["rs/local-ci-hub/Cargo.toml","py/local_ci_hub/pyproject.toml"], "common/docs/local-ci-hub/CHANGELOG.md"),
 "merge-queue": (["rs/merge-queue/Cargo.toml"], "common/docs/merge-queue/CHANGELOG.md"),
 "planner": (["rs/pr-landing-planner/Cargo.toml","py/pr_landing_planner/pyproject.toml"], "common/docs/pr-landing-planner/CHANGELOG.md"),
 "run-agent-prompt": (["py/run_agent_prompt/pyproject.toml"], "common/docs/run-agent-prompt/CHANGELOG.md"),
 "tick-hub": (["rs/tick-hub/Cargo.toml","py/tick_hub/pyproject.toml"], "common/docs/tick-hub/CHANGELOG.md"),
 "vibe-talk": (["vibe-talk/Cargo.toml"], "vibe-talk/CHANGELOG.md"),
 "wrkslots": (["py/wrkslots/pyproject.toml","rs/wrkslotsd/Cargo.toml"], "common/docs/wrkslots/CHANGELOG.md"),
 "wrkviz": (["rs/wrkviz/Cargo.toml","py/wrkviz/pyproject.toml"], "common/docs/wrkviz/CHANGELOG.md"),
}
def git(*a: str) -> str:
    r = subprocess.run(["git",*a],cwd=ROOT,capture_output=True,text=True)
    return r.stdout if r.returncode==0 else ""
def blobs(requests: list[tuple[str,str]], root: Path = ROOT) -> dict[tuple[str,str],str]:
    """Every ``(revision, path)`` text through one ``git cat-file --batch`` (#3140 validate-tests-checkout-shape).

    One ``git show`` per path per tree forked about 5,700 git processes over a 47-commit
    range, and that alone spent the step's 60 CPU seconds before the check could answer;
    the batch process reads the same blobs in well under a second. A path a revision does
    not have is ``""``, as a failed ``git show`` left it. Anything else the batch cannot
    answer cleanly fails the check, because an empty tree would judge changed tools
    against versions nobody read.
    """
    if not requests:
        return {}
    proc = subprocess.Popen(["git","cat-file","--batch"],cwd=root,
                            stdin=subprocess.PIPE,stdout=subprocess.PIPE)
    assert proc.stdin is not None and proc.stdout is not None
    out: dict[tuple[str,str],str] = {}
    try:
        for rev,path in requests:
            proc.stdin.write(f"{rev}:{path}\n".encode()); proc.stdin.flush()
            header = proc.stdout.readline().decode("utf-8","replace").split()
            if header and header[-1]=="missing":
                out[(rev,path)] = ""; continue
            if len(header)!=3 or header[1]!="blob":
                raise SystemExit(f"FAIL cannot read {rev}:{path} through git cat-file --batch: "
                                 f"{' '.join(header) or 'no answer'}")
            size = int(header[2]); data = proc.stdout.read(size); proc.stdout.read(1)
            if len(data)!=size:
                raise SystemExit(f"FAIL short read for {rev}:{path} through git cat-file --batch")
            out[(rev,path)] = data.decode("utf-8","replace")
    except BaseException:
        proc.kill(); proc.wait(); raise
    finally:
        proc.stdin.close(); proc.stdout.close()
    if proc.wait()!=0:
        raise SystemExit("FAIL git cat-file --batch failed")
    return out
def version_of(text: str) -> tuple[int,int,int] | None:
    section=re.search(r'(?ms)^\[(?:package|project)\]\s*$(.*?)(?=^\[|\Z)',text)
    m=re.search(r'(?m)^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"',section.group(1) if section else text)
    return tuple(map(int,m.groups())) if m else None  # type: ignore[return-value]
def is_code(p: str) -> bool:
    name=Path(p).name
    return not (p.endswith((".md",".lock"))
        or "/tests/" in p or "/fixtures/" in p or "/examples/" in p
        or name in {"tests.rs","test.rs"} or name.endswith(("_tests.rs","_test.rs","_test.py"))
        or (name.startswith("test_") and name.endswith(".py"))
        or p.startswith(("common/docs/","cross/","skills/")) or "CHANGELOG" in p)
def headings(t: str) -> set[str]:
    # Both dashes: most changelogs write "## [x] - date", vibe-talk's writes an em dash and its
    # own test pins that form (#2856), so reading only one made every vibe-talk bump fail one check or the other.
    return set(re.findall(r"(?m)^## \[?(\d+\.\d+\.\d+)\]? [-—] \d{4}-\d{2}-\d{2}",t))
def evaluate(changed: list[str], prefixes: dict[str,list[str]], old: dict[str,str],
             new: dict[str,str], trailers: set[str]) -> tuple[list[str],list[str]]:
    errors=[f"unknown No-Version-Bump tool {t}" for t in sorted(trailers-set(TOOLS))]; exempt=[]
    for tool,(manifests,changelog) in TOOLS.items():
        prefs=prefixes.get(tool,["vibe-talk/"] if tool=="vibe-talk" else [])
        if not any(is_code(p) and any(p.startswith(x) for x in prefs) for p in changed):
            continue
        if tool in trailers: exempt.append(tool); continue
        ov=[version_of(old.get(m,"")) for m in manifests]; nv=[version_of(new.get(m,"")) for m in manifests]
        if any(v is None for v in nv): errors.append(f"{tool}: unreadable version"); continue
        if len(set(nv))!=1: errors.append(f"{tool}: editions disagree {nv}"); continue
        if any(o is not None and nv[0] <= o for o in ov):  # type: ignore[operator]
            errors.append(f"{tool}: code changed without version bump (patch basically every commit)"); continue
        ver=".".join(map(str,nv[0]))  # type: ignore[arg-type]
        for m in manifests:
            if m.startswith("py/"):
                init=m.rsplit("/",1)[0]+"/__init__.py"
                if init in new and "__version__" in new[init] and ver not in new[init]: errors.append(f"{tool}: {init} stale")
        if tool=="wrkslots" and ver not in new.get("rs/wrkslotsd/src/config_validate.rs",""): errors.append("wrkslots: runtime constant stale")
        if ver not in headings(new.get(changelog,""))-headings(old.get(changelog,"")):
            errors.append(f"{tool}: changelog lacks new {ver} heading")
    return errors,exempt
def main() -> int:
    ap=argparse.ArgumentParser(description=__doc__,formatter_class=argparse.RawDescriptionHelpFormatter)
    modes=ap.add_mutually_exclusive_group()
    modes.add_argument("--base",metavar="REF",help="judge REF..HEAD plus the worktree (default: $VALIDATE_BASE, else the merge-base with origin/main)")
    modes.add_argument("--self-test",action="store_true",help="prove the judgement on fixtures in a temporary repository")
    a=ap.parse_args()
    if a.self_test:
        prefs={"dirsize":["rs/dirsize/"]}
        old={"rs/dirsize/Cargo.toml":'version = "0.1.0"\n',"common/docs/dirsize/CHANGELOG.md":"## [0.1.0] - 2026-12-13"}
        assert evaluate(["rs/dirsize/src/lib.rs"],prefs,old,old,set())[0]
        assert not evaluate(["rs/dirsize/src/lib.rs"],prefs,old,old,{"dirsize"})[0]
        new={"rs/dirsize/Cargo.toml":'version = "0.1.1"\n',"common/docs/dirsize/CHANGELOG.md":"## [0.1.1] - 2026-12-14\n## [0.1.0] - 2026-12-13"}
        assert not evaluate(["rs/dirsize/src/lib.rs","common/docs/dirsize/CHANGELOG.md"],prefs,old,new,set())[0]
        em=dict(new,**{"common/docs/dirsize/CHANGELOG.md":"## 0.1.1 — 2026-12-14\n## 0.1.0 — 2026-12-13"})
        assert not evaluate(["rs/dirsize/src/lib.rs"],prefs,old,em,set())[0]
        assert not evaluate(["rs/dirsize/tests/x.rs"],prefs,old,old,set())[0]
        assert not evaluate(["rs/dirsize/src/tests.rs","rs/dirsize/src/x_tests.rs"],prefs,old,old,set())[0]
        assert evaluate(["rs/dirsize/Cargo.toml"],prefs,old,old,set())[0]
        assert evaluate(["rs/dirsize/src/lib.rs"],prefs,old,old,{"bogus"})[0]
        # The batch reader (#3140 validate-tests-checkout-shape): a real blob comes back
        # byte for byte, unicode and a missing trailing newline included, a path the
        # revision does not have is "", and the batch keeps answering after that missing
        # path instead of losing its place in the stream.
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            def run(*words: str) -> str:
                return subprocess.run(["git",*words],cwd=root,check=True,
                                      capture_output=True,text=True).stdout
            run("init","-q","-b","main")
            run("config","user.email","check@example.invalid"); run("config","user.name","check")
            text = 'version = "0.1.0"  # em — dash, no trailing newline'
            (root/"a.toml").write_text(text,encoding="utf-8")
            (root/"b.md").write_text("## [0.1.0] - 2026-12-13\n",encoding="utf-8")
            run("add","."); run("commit","-q","-m","base")
            head = run("rev-parse","HEAD").strip()
            got = blobs([(head,"a.toml"),(head,"missing.toml"),(head,"b.md")],root)
            assert got == {(head,"a.toml"):text,(head,"missing.toml"):"",
                           (head,"b.md"):"## [0.1.0] - 2026-12-13\n"}, got
            assert blobs([],root) == {}
        print("check-tool-versions --self-test: PASSED"); return 0
    # An empty --base= is a base somebody named, so it fails closed below
    # rather than falling through to $VALIDATE_BASE (#3367 check-cli-help).
    base=a.base if a.base is not None else os.environ.get("VALIDATE_BASE") or git("merge-base","origin/main","HEAD").strip()
    if not base or not git("rev-parse","--verify",base+"^{commit}").strip():
        print("FAIL no resolvable base",file=sys.stderr); return 1
    # If base is a ref ahead/equal, use it as given (push CI PUSH_BASE); merge-base only for origin default handled above.
    comps=json.loads((ROOT/"validation/components.json").read_text())["components"]
    prefs={k:v.get("source_prefixes",[]) for k,v in comps.items()}
    paths={p for ms,c in TOOLS.values() for p in [*ms,c]} | {str(p.relative_to(ROOT)) for p in ROOT.glob("py/*/__init__.py")} | {"rs/wrkslotsd/src/config_validate.rs"}
    # --parents names each commit's first parent in the same call; a root commit has
    # none, and it keeps the base as its old tree, as the rev-parse fallback did.
    history=[(row[0],row[1] if len(row)>1 else base)
             for row in (line.split() for line in
                         git("rev-list","--reverse","--parents",f"{base}..HEAD").splitlines()) if row]
    work=git("diff","--name-only","HEAD").splitlines()+git("ls-files","--others","--exclude-standard").splitlines()
    # One batch for every tree the range touches, deduplicated: each commit usually
    # repeats the previous commit as its parent, and HEAD may already be in the range.
    revs=sorted({rev for pair in history for rev in pair} | ({"HEAD"} if work else set()))
    texts=blobs([(rev,p) for rev in revs for p in sorted(paths)])
    units=[]
    for c,parent in history:
        units.append((git("diff","--name-only",parent,c).splitlines(),
            {p:texts[(parent,p)] for p in paths},
            {p:texts[(c,p)] for p in paths},
            set(re.findall(r"(?m)^No-Version-Bump:\s*([a-z0-9-]+)\s+\S",git("log","-1","--format=%B",c))),c[:12]))
    if work:
        units.append((work,{p:texts[("HEAD",p)] for p in paths},
            {p:(ROOT/p).read_text(errors="ignore") if (ROOT/p).exists() else "" for p in paths},set(),"worktree"))
    errors=[]; exempt=[]
    for changed,old,new,trailers,label in units:
        e,x=evaluate(changed,prefs,old,new,trailers); errors+=[f"{label}: {i}" for i in e]; exempt+=[f"{label}:{i}" for i in x]
    if exempt: print(f"No-Version-Bump exemptions ({len(exempt)}): {', '.join(exempt)}")
    for error in errors: print(f"FAIL {error}",file=sys.stderr)
    return 1 if errors else 0
if __name__=="__main__": raise SystemExit(main())
