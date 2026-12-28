"""Verify the frozen baseline/candidate and parity of release build inputs."""
import ast,hashlib,json,os,struct,subprocess,sys
from pathlib import Path
assert os.environ.get("GITHUB_REPOSITORY")=="denwir/CodexUsageMonitor"
assert os.environ.get("GITHUB_REF")=="refs/heads/bench/perf-recovery-resize-20261228"
manifest=json.loads(Path("harness/bench/recovery/pinned.json").read_text("utf-8"))
for src in ("pair.py","functional.py"):
    ast.parse((Path("harness/bench/recovery")/src).read_text("utf-8"), filename=src)
print("HARNESS_PYTHON_AST_OK")
def git(root,*cmd):
    return subprocess.check_output(["git","-C",str(root),*cmd],text=True).strip()
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
META=["Cargo.toml","Cargo.lock",".cargo/config.toml","build.rs"]
for folder,label in [(Path("before"),"baseline"),(Path("after"),"candidate")]:
    assert git(folder,"rev-parse","HEAD")==manifest[label],(folder,"commit mismatch")
    assert not git(folder,"status","--porcelain","--untracked-files=no"),(folder,"changed tracked files")
for file in META:
    a,b=Path("before")/file,Path("after")/file
    assert a.exists()==b.exists(),file
    if a.exists():
        assert a.read_bytes()==b.read_bytes(),file
        print("IDENTICAL_BUILD_INPUT",file,sha(a))
if "--built" in sys.argv:
    for folder,label in [(Path("before"),"baseline"),(Path("after"),"candidate")]:
        exe=folder/"target/release/codex-usage-monitor.exe"
        with exe.open("rb") as f:
            assert f.read(2)==b"MZ"
            f.seek(0x3c); pe=struct.unpack("<I",f.read(4))[0];f.seek(pe)
            assert f.read(6)==b"PE\0\0\x64\x86"
        print("MSVC_X64_RELEASE",label,manifest[label],exe.stat().st_size,sha(exe))
