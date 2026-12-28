"""Optional native settings control on the same disposable hosted runner, never a user's desktop."""
import ctypes as C
from ctypes import wintypes as W
from pathlib import Path
import os,platform,sys,json,time,zipfile,io,subprocess as S,sqlite3,tomllib
from datetime import datetime,timezone
if not (os.environ.get("GITHUB_ACTIONS")=="true" and os.environ.get("RUNNER_OS")=="Windows"
        and os.environ.get("GITHUB_REPOSITORY")=="denwir/CodexUsageMonitor"
        and os.environ.get("GITHUB_REF")=="refs/heads/bench/ram-ci-v042-v31-20261228"
        and (os.environ.get("ImageVersion") or os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted")):
    raise RuntimeError("Only a disposable cloud runner on the isolated branch is permitted")
sys.argv.append("1") # reuse identical counter code; the supplemental VM has identifier 4 below
import sample as s
s.REP=4
getid=s.api(s.U,"GetDlgCtrlID",C.c_int,[s.H])
enumcb=C.WINFUNCTYPE(s.B,s.H,W.LPARAM)
enum=s.api(s.U,"EnumChildWindows",s.B,[s.H,enumcb,W.LPARAM])
sendto=s.api(s.U,"SendMessageTimeoutW",W.LPARAM,[s.H,W.UINT,W.WPARAM,W.LPARAM,W.UINT,W.UINT,C.POINTER(s.SZ)])
def controls(h):
    kids={}
    @enumcb
    def cb(w,_):
        i=getid(w)
        if i in (2113,2131):kids[i]=w
        return True
    enum(h,cb,0);return kids
def checked(w):
    result=s.SZ()
    if not sendto(w,0xF0,0,0,2,1000,C.byref(result)):raise RuntimeError("BM_GETCHECK timeout")
    return result.value
def until(fn,seconds=12):
    until_=time.perf_counter()+seconds
    while time.perf_counter()<until_:
        found=fn()
        if found:return found
        time.sleep(.1)
    return None

class Unique(C.Structure):
    _fields_=[("pid",s.D),("created",W.FILETIME)]
class RMInfo(C.Structure):
    _fields_=[("proc",Unique),("app",W.WCHAR*256),("service",W.WCHAR*64),("kind",C.c_int),("flags",s.D),("session",s.D),("restartable",s.B)]
def db_holders(db,pid):
    # Restart Manager query only; no shutdown, restart, exclusive open or deletion. A positive root
    # PID confirms an open resource; a negative result alone does not prove no SQLite connection.
    if not db.exists():return {"file":False}
    dll=C.WinDLL("Rstrtmgr")
    begin=s.api(dll,"RmStartSession",s.D,[C.POINTER(s.D),s.D,W.LPWSTR])
    reg=s.api(dll,"RmRegisterResources",s.D,[s.D,W.UINT,C.POINTER(W.LPCWSTR),W.UINT,s.P,W.UINT,s.P])
    ls=s.api(dll,"RmGetList",s.D,[s.D,C.POINTER(W.UINT),C.POINTER(W.UINT),C.POINTER(RMInfo),C.POINTER(s.D)])
    end=s.api(dll,"RmEndSession",s.D,[s.D])
    h=s.D();key=C.create_unicode_buffer(33);err=begin(C.byref(h),0,key)
    if err:return {"file":True,"error":err}
    try:
        names=(W.LPCWSTR*1)(str(db));err=reg(h,1,names,0,None,0,None)
        if err:return {"file":True,"error":err}
        need=W.UINT();count=W.UINT();why=s.D()
        err=ls(h,C.byref(need),C.byref(count),None,C.byref(why))
        if err==0:return {"file":True,"root_reported":False,"owner_count":0}
        if err!=234 or not 1<=need.value<=128:return {"file":True,"error":err}
        count=W.UINT(need.value+4);arr=(RMInfo*count.value)()
        err=ls(h,C.byref(need),C.byref(count),arr,C.byref(why))
        if err:return {"file":True,"error":err}
        return {"file":True,"root_reported":pid in {q.proc.pid for q in arr[:count.value]},"owner_count":count.value}
    finally:end(h)
def one(label,initial,cum,fixture):
    meta=s.trials[label]={}
    folder=s.WORK/label;folder.mkdir()
    ready=folder/"fixture-count";env=s.scoped_env(folder,ready);cfg=folder/"profile.toml"
    cfg.write_text("[ui]\nmode=\"tray\"\nlocale=\"en-US\"\n[provider]\nexecutable="+json.dumps(str(fixture))+
                   "\n[general]\nnotifications=false\nautostart=false\nportable=true\n[history]\nenabled="+str(initial).lower()+"\n",encoding="utf-8")
    launch=time.perf_counter()
    p=S.Popen([str(cum),"--tray","--portable",str(cfg)],cwd=folder,env=env,stdin=S.DEVNULL,stdout=S.DEVNULL,stderr=S.DEVNULL)
    try:
        if not until(lambda:s.ui_hwnd(p.pid,"cum") and ready.exists(),25):raise RuntimeError("GUI/fixture not ready")
        if initial and not until(lambda:(s.dbinfo(folder).get("rows") or 0)>=2):raise RuntimeError("history was not populated")
        meta["before_db"]=s.dbinfo(folder);meta["before_holders"]=db_holders(folder/"history.sqlite3",p.pid)
        if (not initial) and meta["before_db"]["exists"]:raise RuntimeError("unexpected cold-off DB")
        s.record(label,"pre_warm",s.timed(p,"cum",label,"pre_warm",launch,40))
        s.record(label,"pre_idle",s.timed(p,"cum",label,"pre_idle",launch,120))
        # Same real settings dialog and Save path in both conditions. No production config writes.
        actor=s.ui_hwnd(p.pid,"cum");s.post(actor,0x111,1003,0)
        def dialog():
            h=s.find("CodexUsageMonitor.Settings",None)
            return h if h and s.proc_of(h)==p.pid and s.visible(h) else None
        h=until(dialog)
        if not h:raise RuntimeError("owned Settings not visible")
        kids=controls(h)
        if set(kids)!={2113,2131} or not all(s.visible(x) and s.proc_of(x)==p.pid for x in kids.values()):raise RuntimeError("expected visible controls missing")
        ch,sv=kids[2113],kids[2131];old=checked(ch)
        if old!=int(initial):raise RuntimeError("unexpected History state")
        # Always end OFF. With initial OFF, click twice without applying the intermediate draft.
        for value in ([0] if initial else [1,0]):
            if not s.post(ch,0xF5,0,0) or not until(lambda: checked(ch)==value):raise RuntimeError("checkbox did not switch")
        original=cfg.read_bytes()
        if not s.post(sv,0xF5,0,0) or not until(lambda: not dialog(),18):raise RuntimeError("Save did not close Settings")
        endcfg=tomllib.loads(cfg.read_text(encoding="utf-8-sig"))
        if endcfg.get("history",{}).get("enabled") is not False or endcfg.get("general",{}).get("notifications") is not False:
            raise RuntimeError("saved OFF/OFF not verified")
        meta.update(settings_closed=True,saved_history_off=True,file_changed=original!=cfg.read_bytes())
        s.record(label,"post_warm",s.timed(p,"cum",label,"post_warm",launch,40))
        s.record(label,"post_idle",s.timed(p,"cum",label,"post_idle",launch,120))
        meta["after_db"]=s.dbinfo(folder);meta["after_holders"]=db_holders(folder/"history.sqlite3",p.pid)
        meta["continuous_pid"]=p.pid;meta["fixture_reads"]=int(ready.read_text(encoding="utf-8-sig"))
    finally:
        if p.poll() is None:
            h=s.ui_hwnd(p.pid,"cum")
            if h:s.post(h,0x111,1004,0)
            try:p.wait(timeout=4)
            except S.TimeoutExpired:p.kill();p.wait(timeout=4)
        print("CONTROLMETA",label,json.dumps(meta),flush=True)
def main():
    s.host={"rep":4,"sha":os.getenv("GITHUB_SHA"),"run_id":os.getenv("GITHUB_RUN_ID"),"build":sys.getwindowsversion().build,"cpus":os.cpu_count(),
            "start_utc":datetime.now(timezone.utc).isoformat(),"image_version":os.getenv("ImageVersion"),"runner_image":os.getenv("ImageOS"),"desktop":s.desktop(),
            "cum_zip_sha256":s.CZIP,"cum_exe_sha256":s.CEXE}
    if not s.host["desktop"]["can_try_dashboard"]:
        s.host["skip_reason"]="no verified interactive Explorer desktop";print("SUPPORTED SKIP",s.host);return False
    with zipfile.ZipFile(io.BytesIO(s.download(s.CURL,s.CZIP))) as z:
        ns=[n for n in z.namelist() if n.replace("\\","/").split("/")[-1].lower()=="codex-usage-monitor.exe"]
        assert len(ns)==1 and z.getinfo(ns[0]).file_size==4_401_664
        ce=z.read(ns[0]);assert s.sha(ce)==s.CEXE
    cum=s.WORK/"codex-usage-monitor.exe";cum.write_bytes(ce);fix=s.make_fixture()
    fail=False
    for label,initial in (("off_sham",False),("on_to_off",True)):
        try:one(label,initial,cum,fix)
        except Exception as exc:
            s.trials.setdefault(label,{})["error"]=type(exc).__name__+": "+str(exc);print("CONTROL_ERROR",label,exc,flush=True);fail=True
    return fail
if __name__=="__main__":
    try:bad=main()
    finally:s.save()
    sys.exit(1 if bad else 0)
