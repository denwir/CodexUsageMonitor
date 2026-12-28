"""Native cold-start/restart/resize probe, disposable hosted Windows only.
Input: rep, baseline exe, candidate portable ZIP, manifest. Test extracted actual package.
No personal profiles, no actual Codex CLI, no global settings, no screenshot upload.
"""
import ctypes as C,os,sys,json,time,zipfile,hashlib,tomllib,subprocess as S
from ctypes import wintypes as W
from pathlib import Path,PurePosixPath
import pair as s
if not (os.environ.get("GITHUB_ACTIONS")=="true" and os.environ.get("RUNNER_OS")=="Windows"
    and os.environ.get("GITHUB_REPOSITORY")=="denwir/CodexUsageMonitor"
    and os.environ.get("GITHUB_REF")=="refs/heads/bench/perf-recovery-resize-20261228"
    and (os.environ.get("ImageVersion") or os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted")):
    raise RuntimeError("Only the disposable hosted recovery benchmark runner is allowed")
BASE=s.BASE_EXE; ZIP=s.PATCH_EXE; PIN=json.loads(s.MANIFEST.read_text("utf-8"))
REP=s.REP; OUT=s.OUT; WORK=s.WORK
LABELS=["baseline","candidate"]
getid=s.api(s.U,"GetDlgCtrlID",C.c_int,[s.H])
enumcb=C.WINFUNCTYPE(s.B,s.H,W.LPARAM)
enum=s.api(s.U,"EnumChildWindows",s.B,[s.H,enumcb,W.LPARAM])
parent=s.api(s.U,"GetParent",s.H,[s.H])
sendto=s.api(s.U,"SendMessageTimeoutW",W.LPARAM,[s.H,W.UINT,W.WPARAM,W.LPARAM,W.UINT,W.UINT,C.POINTER(s.SZ)])
def send(h,msg,w=0,l=0):
    out=s.SZ()
    if not sendto(h,msg,w,l,2,1000,C.byref(out)):raise RuntimeError("owned control message timed out")
    return out.value
def until(probe,sec=8):
    deadline=time.perf_counter()+sec
    while time.perf_counter()<deadline:
        val=probe()
        if val:return val
        time.sleep(.1)
    return None
def check_package():
    digest=hashlib.sha256(ZIP.read_bytes()).hexdigest()
    companion=Path(str(ZIP)+".sha256").read_text("ascii").strip().split()
    if len(companion)!=2 or companion[0]!=digest or companion[1]!=ZIP.name:raise RuntimeError("outer ZIP checksum mismatch")
    pkg=WORK/"verified-portable-package";pkg.mkdir()
    with zipfile.ZipFile(ZIP) as z:
        names=z.namelist()
        if len({n.replace(chr(92),"/").lower() for n in names})!=len(names) or z.testzip() is not None:raise RuntimeError("bad package")
        for name in names:
            p=PurePosixPath(name.replace("\\","/"))
            if not p.parts or p.is_absolute() or ".." in p.parts or ":" in p.parts[0]:raise RuntimeError("unsafe archive entry")
        required={"codex-usage-monitor.exe","BUILD-INFO.txt","SHA256SUMS","README.md","config.example.toml","LICENSE","LICENSES/INDEX.txt"}
        if not required.issubset({n.replace("\\","/") for n in names}) or len(names)<20:raise RuntimeError("incomplete portable package")
        if "config.toml" in names:raise RuntimeError("real/prefilled config included")
        z.extractall(pkg)
    exe=pkg/"codex-usage-monitor.exe"; actual=hashlib.sha256(exe.read_bytes()).hexdigest()
    sums=(pkg/"SHA256SUMS").read_text("ascii").strip().split()
    if sums!=[actual,"codex-usage-monitor.exe"]:raise RuntimeError("executable checksum mismatch")
    info=(pkg/"BUILD-INFO.txt").read_text("ascii")
    for literal in ("Git HEAD: "+PIN["candidate"],"Target: x86_64-pc-windows-msvc","Working tree: clean"):
        if literal not in info:raise RuntimeError("provenance mismatch: "+literal)
    meta={"zip_sha256":digest,"zip_bytes":ZIP.stat().st_size,"exe_sha256":actual,"exe_bytes":exe.stat().st_size,
          "entries":len(names),"required_files":sorted(required),"build_info":info,"companion_sha256_verified":True}
    print("PACKAGE_PROVENANCE "+json.dumps(meta,separators=(",",":")),flush=True)
    return exe,meta
def rect(h):
    if not h:return None
    r=W.RECT()
    if not s.rect_api(h,C.byref(r)):return None
    return (r.left,r.top,r.right,r.bottom)
def widget(p):
    h=s.widget_hwnd(p.pid)
    r=rect(h)
    return dict(present=bool(h),visible=bool(h and s.visible(h) and r and r[2]>r[0] and r[3]>r[1]),
                width=r[2]-r[0] if r else None,height=r[3]-r[1] if r else None)
def dialog(p):
    h=s.find("CodexUsageMonitor.Settings",None)
    return h if h and s.proc_of(h)==p.pid and s.visible(h) else None
def own_window(p):
    return s.ui_hwnd(p.pid,"cum")
def timed_cold(p,ready,offline,duration=20):
    start=time.perf_counter();samples=[];first=None
    for i in range(duration*4+1):
        time.sleep(max(0,start+i*.25-time.perf_counter()))
        if p.poll() is not None:raise RuntimeError("process exited during untouched startup")
        w=widget(p);h=own_window(p)
        w.update(t=round(time.perf_counter()-start,3),dashboard=bool(h and s.visible(h)),settings=bool(dialog(p)),
                 modal=s.modal_of(p.pid),root_ready=bool(h and (offline or ready.exists())))
        if w["visible"] and first is None:first=w["t"]
        samples.append(w)
    last=samples[-12:]
    return {"first_visible_sec":first,"visible_n":sum(x["visible"] for x in samples),
        "n":len(samples),"ready":samples[-1]["root_ready"],"stable_last_3s":all(x["visible"] for x in last),
        "no_ui_interaction":not any(x["settings"] or x["dashboard"] or x["modal"] for x in samples),"samples":samples}
def launch_child(binary,args,folder,env):
    # Existing instance would redirect to its old Dashboard. Require no instance before launch.
    if s.find("CodexUsageMonitor.TrayPopup",None):raise RuntimeError("unexpected prior app instance")
    return S.Popen([str(binary),*args],cwd=folder,env=env,stdin=S.DEVNULL,stdout=S.DEVNULL,stderr=S.DEVNULL)
def stop(p):
    h=own_window(p)
    if p.poll() is None and h:s.post(h,0x111,1004,0)
    try:p.wait(timeout=5)
    except S.TimeoutExpired:p.kill();p.wait(timeout=3)
    gone=until(lambda:not s.find("CodexUsageMonitor.TrayPopup",None),3)
    return {"exit_code":p.returncode,"instance_gone":bool(gone)}
def make_profile(folder,fix,implicit,size=None,monitor="primary",offline=False):
    folder.mkdir();ready=folder/"fixture-count";env=s.scoped_env(folder,ready)
    if implicit:
        p=Path(env["LOCALAPPDATA"])/"CodexUsageMonitor";p.mkdir()
        cfg=p/"config.toml";args=[]
    else:cfg=folder/"profile.toml";args=["--tray","--portable",str(cfg)]
    provider=folder/"missing-provider.exe" if offline else fix
    text="[ui]\nmode=\"auto\"\nlocale=\"en-US\"\n[ui.monitors]\nmode="+json.dumps(monitor)+"\n"
    if size:text+="[ui.widget]\nsize="+json.dumps(size)+"\n"
    text+="[provider]\nexecutable="+json.dumps(str(provider))+"\n[general]\nautostart=false\nnotifications=false\nportable="+str(not implicit).lower()+"\n[history]\nenabled=false\n"
    cfg.write_text(text,"utf-8")
    return ready,env,cfg,args
def children(root,ids,pid):
    out={}
    @enumcb
    def cb(h,_):
        i=getid(h)
        if i in ids and s.proc_of(h)==pid and s.visible(h):out[i]=h
        return True
    enum(root,cb,0);return out
def resize_save(p,cfg):
    h=own_window(p)
    meta={"attempted":False,"verified":False}
    if not h:return meta
    meta["attempted"]=True
    if not s.post(h,0x111,1003,0):return meta|{"reason":"settings command failed"}
    d=until(lambda:dialog(p),8)
    if not d:return meta|{"reason":"settings dialog unavailable"}
    try:
        btn=until(lambda:children(d,{2201},p.pid).get(2201),5)
        if not btn or not s.post(btn,0xf5,0,0):return meta|{"reason":"appearance navigation unavailable"}
        controls=until(lambda:(z if set(z:=children(d,{2136,2131},p.pid))=={2136,2131} else None),5)
        if not controls:return meta|{"reason":"owned Widget Size/Save controls missing"}
        combo,sv=controls[2136],controls[2131]
        old=send(combo,0x147);new=2 if old!=2 else 0
        before_config_sha=s.sha(cfg.read_bytes())
        meta.update(old_selection=old,requested_selection=new)
        if send(combo,0x14e,new)!=new or send(combo,0x147)!=new:return meta|{"reason":"native size selection did not change"}
        ph=parent(combo)
        if not ph or s.proc_of(ph)!=p.pid:return meta|{"reason":"combo parent unverified"}
        s.post(ph,0x111,(1<<16)|2136,combo)
        if not s.post(sv,0xf5,0,0) or not until(lambda:not dialog(p),18):return meta|{"reason":"settings Save did not close"}
        saved=tomllib.loads(cfg.read_text("utf-8-sig"))
        actual=saved.get("ui",{}).get("widget",{}).get("size","medium")
        meta.update(actual_saved_size=actual,config_bytes_changed=s.sha(cfg.read_bytes())!=before_config_sha)
        if actual!=("large" if new==2 else "small") or not meta["config_bytes_changed"]:return meta|{"reason":"explicit non-default size not persisted"}
        assert saved["ui"]["mode"]=="auto" and saved["history"]["enabled"] is False
        return {"attempted":True,"verified":True,"old_selection":old,"new_selection":new,"saved_size":saved["ui"]["widget"]["size"],
                "widget_visible_after_save":bool(until(lambda:widget(p)["visible"],10))}
    except Exception as e:return meta|{"reason":type(e).__name__+": "+str(e)}
    finally:
        if (d:=dialog(p)):s.post(d,0x10,0,0);until(lambda:not dialog(p),3)
def fullscreen_recovery(p,env,folder,sentinel):
    before=widget(p);result={"before":before,"verified":False,"attempted":False}
    if not before["visible"]:return result|{"reason":"no widget before fullscreen"}
    procs=[]
    try:
        def spawn(name):
            child=S.Popen([str(sentinel),name],cwd=folder,env=env,stdin=S.DEVNULL,stdout=S.DEVNULL,stderr=S.DEVNULL)
            procs.append(child)
            h=until(lambda:h if (h:=s.find(None,"CI PERF Sentinel "+name)) and s.proc_of(h)==child.pid and s.visible(h) else None,6)
            return child,h
        a,ha=spawn("A");f,hf=spawn("F")
        if not ha or not hf:return result|{"reason":"controlled windows unavailable"}
        s.setfg(hf);w=rect(hf)
        if not until(lambda:s.fg()==hf,3) or not w or w[0]>0 or w[1]>0 or w[2]<s.sysmetric(0) or w[3]<s.sysmetric(1):
            return result|{"reason":"fullscreen foreground/cover not verified"}
        result["attempted"]=True
        hidden=until(lambda:not widget(p)["visible"],8)
        result["confirmed_hidden"]=bool(hidden)
        s.post(hf,0x10,0,0);f.wait(timeout=4)
        s.setfg(ha)
        result["regular_foreground_after"]=bool(until(lambda:s.fg()==ha,3))
        result["visible_after"]=bool(until(lambda:widget(p)["visible"],10))
        after=widget(p);result["after"]=after
        result["same_size"]=after["width"]==before["width"] and after["height"]==before["height"]
        result["verified"]=bool(hidden and result["regular_foreground_after"] and result["visible_after"] and result["same_size"])
        return result
    except Exception as e:return result|{"reason":type(e).__name__+": "+str(e)}
    finally:
        for x in procs:
            if x.poll() is None:
                # only our own retained sentinel instance
                h=next((v for n in ("A","F") if (v:=s.find(None,"CI PERF Sentinel "+n)) and s.proc_of(v)==x.pid),None)
                if h:s.post(h,0x10,0,0)
                try:x.wait(timeout=3)
                except S.TimeoutExpired:x.kill();x.wait(timeout=3)
def trial(label,binary,case,fix,sentinel):
    implicit=case=="implicit_default"
    offline=case=="offline"
    folder=WORK/(label+"-"+case)
    ready,env,cfg,args=make_profile(folder,fix,implicit,"small" if case=="portable_nondefault" else None,
                                 "all" if case=="portable_nondefault" else "primary",offline)
    initial_sha=s.sha(cfg.read_bytes());meta={"case":case,"offline":offline,"no_arguments":implicit}
    # Explicitly no settings actions until the untouched startup observation is finished.
    p=launch_child(binary,args,folder,env)
    try:
        meta["cold"]=timed_cold(p,ready,offline)
        meta["config_unchanged_before_ui"]=s.sha(cfg.read_bytes())==initial_sha
        if case=="portable_nondefault":
            meta["fullscreen"]=fullscreen_recovery(p,env,folder,sentinel)
            meta["resize_save"]=resize_save(p,cfg)
    finally:meta["shutdown"]=stop(p)
    # Restart with precisely those bytes (including a native size Save if it succeeded).
    if case!="offline":
        saved=s.sha(cfg.read_bytes())
        if ready.exists():ready.unlink() # only the synthetic ready marker, not configuration/history
        p=launch_child(binary,args,folder,env)
        try:
            meta["restart"]=timed_cold(p,ready,False)
            meta["restart_same_config"]=s.sha(cfg.read_bytes())==saved
        finally:meta["restart_shutdown"]=stop(p)
    meta["no_db"]=not (folder/"history.sqlite3").exists()
    return meta
def valid_cold(x):
    return x.get("ready") and x.get("stable_last_3s") and x.get("no_ui_interaction")
def main():
    report={"rep":REP,"run_id":os.getenv("GITHUB_RUN_ID"),"head":os.getenv("GITHUB_SHA"),"pins":PIN,"desktop":s.desktop(),"trials":{}}
    errors=[]
    try:
        if not report["desktop"]["can_try_dashboard"]:raise RuntimeError("no verified interactive desktop/taskbar")
        candidate,package=check_package();report["package"]=package
        report["baseline_sha256"]=s.sha(BASE.read_bytes())
        fix=s.make_fixture();sentinel=s.make_sentinel()
        order=LABELS if REP==1 else list(reversed(LABELS))
        for label in order:
            report["trials"][label]={}
            for case in ("portable_nondefault",):
                try:r=trial(label,BASE if label=="baseline" else candidate,case,fix,sentinel)
                except Exception as e:r={"error":type(e).__name__+": "+str(e)}
                report["trials"][label][case]=r
                print("FUNCTIONAL_CASE",label,case,json.dumps({k:({a:b for a,b in v.items() if a!="samples"} if isinstance(v,dict) else v) for k,v in r.items()},separators=(",",":")),flush=True)
        for label in LABELS:
            for case,r in report["trials"][label].items():
                pre=label+"/"+case
                if r.get("error") or not valid_cold(r.get("cold",{})) or not r.get("config_unchanged_before_ui") or r.get("shutdown")!={"exit_code":0,"instance_gone":True}:
                    errors.append(pre+"/cold")
                if case!="offline" and (not valid_cold(r.get("restart",{})) or not r.get("restart_same_config") or r.get("restart_shutdown")!={"exit_code":0,"instance_gone":True}):
                    errors.append(pre+"/restart")
        b=report["trials"]["baseline"]["portable_nondefault"];p=report["trials"]["candidate"]["portable_nondefault"]
        for label,r in (("baseline",b),("candidate",p)):
            if not (r.get("resize_save",{}).get("verified") and r["resize_save"].get("widget_visible_after_save")):
                errors.append(label+"/explicit native resize not verified")
        if b.get("fullscreen",{}).get("verified") and not p.get("fullscreen",{}).get("verified"):
            errors.append("candidate/fullscreen recovery regression")
    except Exception as e:errors.append(type(e).__name__+": "+str(e))
    report["errors"]=errors
    (OUT/("functional-rep%d.json"%REP)).write_text(json.dumps(report,indent=2),encoding="utf-8")
    print("FUNCTIONAL_VALIDATION_ISSUES",errors,flush=True)
    return bool(errors)
if __name__=="__main__":sys.exit(1 if main() else 0)
