"""Read-only process counters for two fixed public releases on disposable x64 Windows CI.
No real Codex account, install, process trim, privilege elevation or interactive user data.
Run with: python -u bench/cloud_ram/sample.py 1|2|3. Outputs are numeric/fixture-only.
"""
import base64, csv, ctypes as C, hashlib, io, json, os, platform, shutil, sqlite3, statistics
import struct, subprocess as S, sys, tempfile, time, urllib.request, zipfile, zlib
from ctypes import wintypes as W
from pathlib import Path
from datetime import datetime, timezone

REP=int(sys.argv[1])
assert REP in (1, 2, 3) and os.name=="nt" and struct.calcsize("P")==8
OUT=Path("bench-output").absolute(); OUT.mkdir(exist_ok=True)
WORK=Path(tempfile.mkdtemp(prefix="paired-release-ram-"))
MIB=1024**2
REPO="https://github.com/"
CZIP="28d48df3437beb530317acaf3c929a1cfd3531b3919f1c6924d2477354a54aa3"
CEXE="598b5ff3d85f294313d6586ef1296043e78942bc4c97dd910956a24694aefa6b"
BSETUP="ab95a705c358e9ba861efb4cda165d0289372e439eab039ba428d01467737b71"
BEXE="233d4d2b09569b34e9398a7d45a445488ad9930d941e1de5a522c925dc207afd"
CURL=REPO+"denwir/CodexUsageMonitor/releases/download/v0.4.2/CodexUsageMonitor-v0.4.2-windows-x64.zip"
BURL=REPO+"ferloom/Wireless-Device-Battery-Monitor/releases/download/v3.1/BatteryHub-Taskbar-Setup-v3.1.exe"
def sha(b): return hashlib.sha256(b).hexdigest()
def download(url,digest):
    req=urllib.request.Request(url,headers={"User-Agent":"paired-release-benchmark"})
    with urllib.request.urlopen(req,timeout=70) as stream:
        b=stream.read(14_000_001)
    if len(b)>14_000_000 or sha(b)!=digest: raise RuntimeError("release asset digest mismatch")
    return b
def unpack():
    a=download(CURL,CZIP)
    with zipfile.ZipFile(io.BytesIO(a)) as z:
        ns=[n for n in z.namelist() if n.replace("\\","/").split("/")[-1].lower()=="codex-usage-monitor.exe"]
        assert len(ns)==1 and z.getinfo(ns[0]).file_size==4_401_664
        ce=z.read(ns[0]); assert sha(ce)==CEXE
    b=download(BURL,BSETUP)
    # Do not execute the installer: the release includes the signed app as a contiguous PE.
    pos=0; be=None
    while True:
        j=b.find(b"MZ",pos)
        if j<0: break
        pos=j+2
        if j+7_026_872>len(b): continue
        nt=struct.unpack_from("<I",b,j+0x3c)[0]
        if not (64<=nt<=1024 and b[j+nt:j+nt+6]==b"PE\0\0\x64\x86"): continue
        test=memoryview(b)[j:j+7_026_872]
        if sha(test)==BEXE: be=bytes(test); break
    if be is None: raise RuntimeError("Pinned embedded PE not found")
    cpath=WORK/"codex-usage-monitor.exe"; cpath.write_bytes(ce)
    bpath=WORK/"batteryhub-taskbar.exe"; bpath.write_bytes(be)
    return cpath,bpath
CS=r'''
using System;
using System.IO;
using System.Web.Script.Serialization;
using System.Collections.Generic;
class RamFixture {
 static int Main(string[] args) {
  if(args.Length<3 || args[0]!="app-server" || args[1]!="--listen" || args[2]!="stdio://") return 2;
  var j=new JavaScriptSerializer(); string line; bool initialized=false; int reads=0;
  long now=(long)(DateTime.UtcNow-new DateTime(1970,1,1,0,0,0,DateTimeKind.Utc)).TotalSeconds;
  while((line=Console.ReadLine())!=null) {
   var q=j.Deserialize<Dictionary<string,object>>(line); string m=Convert.ToString(q["method"]); object v;
   if(m=="initialized"){ initialized=true; continue; }
   if(m=="initialize") v=new {userAgent="release-benchmark-fixture"};
   else if(m=="account/read" && initialized) v=new {account=new {type="chatgpt",email="bench@example.invalid",planType="plus"},workspaceRouting=new {chatgptAccountId="bench-workspace"}};
   else if(m=="account/rateLimits/read" && initialized) v=new {accountId="bench-workspace",rateLimits=new {limitId="codex",primary=new {windowDurationMins=300,usedPercent=27,resetsAt=now+12000},secondary=new {windowDurationMins=10080,usedPercent=44,resetsAt=now+480000}}};
   else return 3;
   Console.WriteLine(j.Serialize(new {id=q["id"],result=v})); Console.Out.Flush();
   if(m=="account/rateLimits/read") File.WriteAllText(Environment.GetEnvironmentVariable("BENCH_READY"),(++reads).ToString());
  } return 0;
 }
}
'''
def make_fixture():
    p=WORK/"ram-fixture.cs"; p.write_text(CS,"utf-8"); exe=WORK/"ram-fixture.exe"
    csc=Path(os.environ["SystemRoot"])/"Microsoft.NET/Framework64/v4.0.30319/csc.exe"
    S.run([str(csc),"/nologo","/optimize+","/target:exe","/platform:x64","/r:System.Web.Extensions.dll","/out:"+str(exe),str(p)],check=True,timeout=45)
    return exe

K=C.WinDLL("kernel32",use_last_error=True); U=C.WinDLL("user32",use_last_error=True)
D=W.DWORD; B=W.BOOL; H=W.HANDLE; P=C.c_void_p; SZ=C.c_size_t; UL=C.c_ulonglong
def api(lib,name,ret,args):
    f=getattr(lib,name); f.argtypes=args; f.restype=ret; return f
class PE(C.Structure):
    _fields_=[("size",D),("cnt",D),("pid",D),("heap",SZ),("module",D),("threads",D),("parent",D),("base",W.LONG),("flags",D),("name",W.WCHAR*260)]
class MEM(C.Structure):
    _fields_=[("cb",D),("pf",D)]+[(s,SZ) for s in ("peak_ws","ws","pp","p","pnp","np","file","file_peak","private","pws")]+[("shared_commit",UL)]
class PERF(C.Structure):
    _fields_=[("length",D),("load",D)]+[(s,UL) for s in ("total","available","total_pf","avail_pf","total_virtual","avail_virtual","extended")]
assert C.sizeof(MEM)==96 and C.sizeof(PE)==568
snap=api(K,"CreateToolhelp32Snapshot",H,[D,D]); first=api(K,"Process32FirstW",B,[H,C.POINTER(PE)]); nxt=api(K,"Process32NextW",B,[H,C.POINTER(PE)])
op=api(K,"OpenProcess",H,[D,B,D]); close=api(K,"CloseHandle",B,[H]); times=api(K,"GetProcessTimes",B,[H]+[C.POINTER(UL)]*4)
memory=api(K,"K32GetProcessMemoryInfo",B,[H,P,D]); handlecount=api(K,"GetProcessHandleCount",B,[H,C.POINTER(D)])
gui=api(U,"GetGuiResources",D,[H,D]); find=api(U,"FindWindowW",H,[W.LPCWSTR,W.LPCWSTR])
findex=api(U,"FindWindowExW",H,[H,H,W.LPCWSTR,W.LPCWSTR]); owner=api(U,"GetWindowThreadProcessId",D,[H,C.POINTER(D)])
visible=api(U,"IsWindowVisible",B,[H]); post=api(U,"PostMessageW",B,[H,W.UINT,W.WPARAM,W.LPARAM])
openscreen=api(U,"OpenInputDesktop",H,[D,B,D]); closescreen=api(U,"CloseDesktop",B,[H]); sysmetric=api(U,"GetSystemMetrics",C.c_int,[C.c_int]); session=api(K,"ProcessIdToSessionId",B,[D,C.POINTER(D)])
console=api(K,"WTSGetActiveConsoleSessionId",D,[]); physical=api(K,"GlobalMemoryStatusEx",B,[C.POINTER(PERF)])
def phys():
    m=PERF();m.length=C.sizeof(m)
    return (m.total,m.available,m.load) if physical(C.byref(m)) else (None,None,None)
def sid(pid):
    d=D();return d.value if session(pid,C.byref(d)) else None
def proc_of(hwnd):
    if not hwnd:return 0
    d=D();owner(hwnd,C.byref(d));return d.value
def ui_hwnd(pid,app):
    h=find("CodexUsageMonitor.TrayPopup",None) if app=="cum" else find("BatteryHub.Taskbar.Main",None)
    return h if h and proc_of(h)==pid else None
def widget_visible(pid):
    bar=find("Shell_TrayWnd",None)
    for h in (find("STATIC","Codex Usage Widget"),findex(bar,None,"STATIC","Codex Usage Widget") if bar else None):
        if h and proc_of(h)==pid and visible(h):return True
    return False
def desktop():
    inp=openscreen(0,False,1); desk=bool(inp)
    if inp:closescreen(inp)
    h=find("Shell_TrayWnd",None)
    sess=sid(os.getpid());tbs=sid(proc_of(h)) if h else None
    return dict(input_desktop_access=desk,shell_taskbar=bool(h),shell_session=tbs,runner_session=sess,
                active_console_session=console(),monitors=sysmetric(80),width=sysmetric(0),height=sysmetric(1),
                can_try_dashboard=bool(desk and h and sess==tbs and sess not in (0,None) and sysmetric(80)>0))
def proc_tree(root):
    h=snap(2,0)
    if h in (None,P(-1).value):raise C.WinError(C.get_last_error())
    rows={}; e=PE();e.size=C.sizeof(e)
    try:
        ok=first(h,C.byref(e))
        while ok:
            rows[e.pid]=(e.parent,e.threads,e.name)
            ok=nxt(h,C.byref(e))
    finally:close(h)
    if root not in rows:return {}
    todo=[root]; out={}
    while todo:
        pid=todo.pop()
        if pid in out:continue
        out[pid]=rows[pid];todo.extend(p for p,r in rows.items() if r[0]==pid and p!=pid)
    return out
def metrics(pid):
    h=op(0x410,False,pid)
    if not h:return None
    try:
        m=MEM();m.cb=C.sizeof(m);m.pws=SZ(-1).value
        if not memory(h,C.byref(m),m.cb):
            m.cb=80
            if not memory(h,C.byref(m),m.cb):return None
            pws=None
        else:pws=m.pws if m.pws<=m.ws else None
        a,b,c,d=UL(),UL(),UL(),UL()
        if not times(h,C.byref(a),C.byref(b),C.byref(c),C.byref(d)):return None
        hc=D()
        return dict(start100=a.value,ws=m.ws,pws=pws,private=m.private,pf=m.pf,cpu100=c.value+d.value,
                    handles=hc.value if handlecount(h,C.byref(hc)) else None,gdi=gui(h,0),user=gui(h,1))
    finally:close(h)

def bh_widget(pid):
    b=find("Shell_TrayWnd",None)
    for h in (find("BatteryHub.Taskbar.Strip",None),findex(b,None,"BatteryHub.Taskbar.Strip",None) if b else None):
        if h and proc_of(h)==pid and visible(h):return True
    return False
def modal_of(pid):
    h=None
    for _ in range(32):
        h=findex(None,h,"#32770",None)
        if not h:return False
        if proc_of(h)==pid and visible(h):return True
    return False
def scoped_env(folder,ready):
    allow="SystemRoot WINDIR SystemDrive ComSpec PATH PATHEXT TEMP TMP USERPROFILE USERNAME HOMEDRIVE HOMEPATH APPDATA LOCALAPPDATA ProgramData ProgramFiles ProgramFiles(x86) ProgramW6432 CommonProgramFiles CommonProgramFiles(x86) PROCESSOR_ARCHITECTURE NUMBER_OF_PROCESSORS PUBLIC ALLUSERSPROFILE OS".upper().split()
    env={k:v for k,v in os.environ.items() if k.upper() in allow}
    for v in ("LOCALAPPDATA","APPDATA","TEMP","TMP","CODEX_HOME"):
        p=folder/v;p.mkdir(exist_ok=True);env[v]=str(p)
    env["BENCH_READY"]=str(ready)
    return env
FIELDS="rep case phase tick sec since_launch pid ppid root image start100 cpu100 pf ws pws private threads handles gdi user complete_members ui_ready visible_widget dashboard_visible modal_visible avail_phys".split()
detail=[]; summaries={}; trials={}; host=None
def writejson(name,obj):
    (OUT/name).write_text(json.dumps(obj,indent=2,ensure_ascii=False),encoding="utf-8")
def pf_rate(a,b,dt):
    # DWORD PageFaultCount is cumulative and may wrap; this is not a hard-fault counter.
    return ((b-a)&0xffffffff)/dt
def quant(v,q):
    v=sorted(x for x in v if x is not None)
    if not v:return None
    t=q*(len(v)-1);i=int(t)
    return v[i]+(v[min(i+1,len(v)-1)]-v[i])*(t-i)
def stats(rows):
    by={}
    for x in rows:by.setdefault(x["tick"],[]).append(x)
    rt=[r for r in rows if r["root"]]
    if not rt:return {"n":0}
    t0,t1=rt[0],rt[-1];delta=t1["sec"]-t0["sec"]
    def num(x):return None if x is None else round(x,5)
    result={"n":len(rt),"span_sec":num(delta),"logical_cpus":os.cpu_count(),
            "complete_tree_n":sum(x["complete_members"] for x in rt),"root_pws_valid_n":sum(x["pws"] is not None for x in rt),
            "widget_visible_n":sum(x["visible_widget"] for x in rt),"dashboard_visible_n":sum(x["dashboard_visible"] for x in rt),
            "modal_visible_n":sum(x["modal_visible"] for x in rt),"pid":t0["pid"],"ui_ready_n":sum(x["ui_ready"] for x in rt)}
    for k in ("pws","ws","private","threads","handles","gdi","user"):
        factor=MIB if k in ("pws","ws","private") else 1
        ns=[r[k]/factor for r in rt if r[k] is not None]
        result[k]=[num(quant(ns,0.5)),num(quant(ns,0.95)),num(max(ns) if ns else None)]
    ts=[sum(r["private"] for r in xs)/MIB for xs in by.values() if xs[0]["complete_members"]]
    result["tree_private"]=[num(quant(ts,0.5)),num(quant(ts,0.95)),num(max(ts) if ts else None)]
    result["images"]=sorted({r["image"] for r in rows})
    if delta>0 and t0["start100"]==t1["start100"]:
        cpu=(t1["cpu100"]-t0["cpu100"])/10000000/delta
        result.update(cpu_one_core_pct=num(cpu*100),cpu_host_pct=num(cpu*100/os.cpu_count()),cpu_s_min=num(cpu*60),
                      faults_per_sec=num(pf_rate(t0["pf"],t1["pf"],delta)))
    return result
def gather(proc,app,label,phase,tick,phase_start,launch):
    if proc.poll() is not None:raise RuntimeError("root exited: "+str(proc.returncode))
    now=time.perf_counter();tree=proc_tree(proc.pid);vals=[]
    hw=ui_hwnd(proc.pid,app);wv=int(widget_visible(proc.pid) if app=="cum" else bh_widget(proc.pid))
    common=dict(rep=REP,case=label,phase=phase,tick=tick,sec=round(now-phase_start,6),since_launch=round(now-launch,6),
                visible_widget=wv,dashboard_visible=int(bool(hw and visible(hw) and app=="cum")),ui_ready=int(bool(hw)),
                modal_visible=int(modal_of(proc.pid)),avail_phys=phys()[1])
    for pid,(ppid,threads,name) in tree.items():
        m=metrics(pid)
        if m is None:continue
        vals.append(dict(common,**m,pid=pid,ppid=ppid,threads=threads,image=name,root=int(pid==proc.pid)))
    if not any(r["root"] for r in vals):raise RuntimeError("root counters unavailable")
    for r in vals:r["complete_members"]=int(len(vals)==len(tree))
    detail.extend(vals)
    return vals
def timed(proc,app,label,phase,launch,duration):
    rows=[]; start=time.perf_counter()
    for i in range(duration+1):
        time.sleep(max(0,start+i-time.perf_counter()))
        rows.extend(gather(proc,app,label,phase,i,start,launch))
    return rows
def dbinfo(folder):
    db=folder/"history.sqlite3"; info={"exists":db.exists(),"rows":None}
    if db.exists():
        try:
            with sqlite3.connect(db.as_uri()+"?mode=ro",uri=True,timeout=1) as conn:
                info["rows"]=conn.execute("select count(*) from usage_samples").fetchone()[0]
        except sqlite3.Error as exc: info["check_error"]=type(exc).__name__
    return info
def record(label,phase,rows):
    s=stats(rows);summaries[label+"/"+phase]=s
    print("SERIES "+label+"/"+phase+" "+json.dumps(s,separators=(",",":")),flush=True)
def cases(cum,bh,fixture):
    # Each runner gets all cases serially; vary the order of the app pair and controls across VMs.
    return {1:["battery","auto_on","tray_on","auto_off"],2:["auto_on","battery","auto_off","tray_on"],3:["tray_on","auto_off","battery","auto_on"]}[REP]
def run_case(label,cum,bh,fixture):
    app="bh" if label=="battery" else "cum"; folder=WORK/label;folder.mkdir()
    ready=folder/"fixture-count";env=scoped_env(folder,ready);cfg=folder/"profile.toml"
    if app=="cum":
        mode="tray" if label=="tray_on" else "auto"; hist=label!="auto_off"
        cfg.write_text("[ui]\nmode="+json.dumps(mode)+"\nlocale=\"en-US\"\n[provider]\nexecutable="+json.dumps(str(fixture))+
                       "\n[general]\nnotifications=false\nautostart=false\nportable=true\n[history]\nenabled="+str(hist).lower()+"\n",encoding="utf-8")
        args=[str(cum),"--tray","--portable",str(cfg)]
    else:
        # Only a clean hosted VM, never overwrite a real profile. Disable the first-run help prompt.
        import winreg as R
        key=r"Software\BatteryHub\Taskbar"
        try:
            with R.OpenKey(R.HKEY_CURRENT_USER,key): pass
            raise RuntimeError("unexpected pre-existing BatteryHub settings")
        except FileNotFoundError: pass
        with R.CreateKey(R.HKEY_CURRENT_USER,key) as k:
            for n,v in (("WelcomeShown",1),("AutoCheckUpdates",0),("SilentUpdates",0)):
                R.SetValueEx(k,n,0,R.REG_DWORD,v)
        args=[str(bh)]
    meta=trials[label]={"ready":False,"desktop":desktop(),"sample_errors":[]};launch=time.perf_counter()
    proc=S.Popen(args,cwd=folder,env=env,stdin=S.DEVNULL,stdout=S.DEVNULL,stderr=S.DEVNULL)
    try:
        # Keep launch measurements separate from the steady window. Readiness is an owned HWND
        # and, for CUM, a completed response from the pinned synthetic account/rate-limit RPC.
        early=[]
        for i in range(26):
            time.sleep(max(0,launch+i-time.perf_counter()))
            early.extend(gather(proc,app,label,"startup",i,launch,launch))
            if ui_hwnd(proc.pid,app) and (app=="bh" or ready.exists()):
                meta.update(ready=True,seconds_to_observed_ready=round(time.perf_counter()-launch,4));break
        if early:record(label,"startup",early)
        if not meta["ready"]:raise RuntimeError("missing app readiness / fixture")
        warm=timed(proc,app,label,"warm",launch,60);record(label,"warm",warm)
        base=timed(proc,app,label,"idle",launch,300);record(label,"idle",base)
        if app=="cum":
            meta["fixture_reads"]=int(ready.read_text(encoding="utf-8-sig"))
            meta["history"]=dbinfo(folder)
            meta["expected_history_ok"]=(not meta["history"]["exists"]) if not hist else bool((meta["history"]["rows"] or 0)>=2)
        if label=="auto_on":
            meta["dashboard_test"]="skipped: no interactive Explorer desktop"
            if meta["desktop"]["can_try_dashboard"] and not any(x["dashboard_visible"] or x["modal_visible"] for x in base if x["root"]):
                # Launch the same EXE again, the application's native public route to its dashboard.
                meta["dashboard_test"]="attempted"
                helper=S.run(args,cwd=folder,env=env,stdin=S.DEVNULL,stdout=S.DEVNULL,stderr=S.DEVNULL,timeout=10)
                h=ui_hwnd(proc.pid,app)
                for _ in range(40):
                    if h and visible(h):break
                    time.sleep(.1)
                if helper.returncode==0 and h and visible(h):
                    opened=timed(proc,app,label,"dashboard_open",launch,4)
                    post(h,0x0010,0,0) # native WM_CLOSE maps to hide on this owned CUM HWND
                    for _ in range(40):
                        if not visible(h):break
                        time.sleep(.1)
                    if all(r["dashboard_visible"] for r in opened if r["root"]) and not visible(h):
                        meta["dashboard_test"]="open and close verified (HWND)"
                        cool=timed(proc,app,label,"post_warm",launch,60);record(label,"post_warm",cool)
                        after=timed(proc,app,label,"post_dashboard_idle",launch,300);record(label,"post_dashboard_idle",after)
                    else: meta["dashboard_test"]="unverified visibility transition"
                else: meta["dashboard_test"]="dashboard did not visibly open"
            elif meta["desktop"]["can_try_dashboard"]:meta["dashboard_test"]="skipped: non-idle dashboard or visible dialog"
    finally:
        if proc.poll() is None:
            h=ui_hwnd(proc.pid,app)
            if h:
                if app=="cum": post(h,0x0111,1004,0)
                else: post(h,0x0010,0,0)
            try: proc.wait(timeout=4)
            except S.TimeoutExpired:
                # The root is our own retained live process; no other processes are stopped.
                proc.kill();proc.wait(timeout=4)
        meta["final_exit_code"]=proc.returncode
        print("CASEMETA "+label+" "+json.dumps(meta,separators=(",",":")),flush=True)
def save():
    p=OUT/("samples-rep%d.csv"%REP)
    with p.open("w",encoding="utf-8",newline="") as out:
        w=csv.DictWriter(out,fieldnames=FIELDS,lineterminator="\n");w.writeheader();w.writerows(detail)
    dossier={"host":host,"trials":trials,"series":summaries}
    writejson("report-rep%d.json"%REP,dossier)
    # The artifact is primary; a compressed exact replica in the public CI log is a fallback for
    # reviewers whose connector can read job logs but cannot fetch artifact binaries.
    for path in (p,OUT/("report-rep%d.json"%REP)):
        data=path.read_bytes();s=base64.b64encode(zlib.compress(data,9)).decode()
        print("BDIG",path.name,sha(data),len(data),len(s))
        for i in range(0,len(s),1400):print("BCHUNK",path.name,i,s[i:i+1400])
def main():
    global host
    if not (os.environ.get("GITHUB_ACTIONS")=="true" and os.environ.get("RUNNER_OS")=="Windows"
            and os.environ.get("GITHUB_REPOSITORY")=="denwir/CodexUsageMonitor"
            and os.environ.get("GITHUB_REF")=="refs/heads/bench/ram-ci-v042-v31-20261228"
            and (os.environ.get("ImageVersion") or os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted")):
        raise RuntimeError("only the approved disposable GitHub runner/benchmark branch is supported")
    tot,free,load=phys()
    host={"rep":REP,"start_utc":datetime.now(timezone.utc).isoformat(),"windows":platform.platform(),"build":sys.getwindowsversion().build,"python":sys.version.split()[0],
          "cpus":os.cpu_count(),"total_physical_bytes":tot,"initial_available_bytes":free,"desktop":desktop(),
          "runner_image":os.getenv("ImageOS"),"image_version":os.getenv("ImageVersion"),"run_id":os.getenv("GITHUB_RUN_ID"),
          "sha":os.getenv("GITHUB_SHA"),"cum_zip_sha256":CZIP,"cum_exe_sha256":CEXE,"bh_setup_sha256":BSETUP,"bh_exe_sha256":BEXE,
          "schema":"v1: bytes; CPU = cumulative 100 ns units; pf = all cumulative faults, not hard faults; x64 PROCESS_MEMORY_COUNTERS_EX2"}
    print("HOST "+json.dumps(host),flush=True)
    cum,bh=unpack();fixture=make_fixture();errs=[]
    for label in cases(cum,bh,fixture):
        print("BEGIN "+label,flush=True)
        try:run_case(label,cum,bh,fixture)
        except Exception as exc:
            trials.setdefault(label,{})["error"]=type(exc).__name__+": "+str(exc);errs.append(label)
            print("CASE_ERROR",label,trials[label]["error"],flush=True)
    for label,m in trials.items():
        s=summaries.get(label+"/idle",{})
        if not (m.get("ready") and s.get("n")==301 and s.get("root_pws_valid_n")==301 and (label=="battery" or m.get("expected_history_ok"))):
            if label not in errs:errs.append(label)
    print("VALIDATION_ISSUES",errs);return bool(errs)
if __name__=="__main__":
    try: failed=main()
    finally: save()
    sys.exit(1 if failed else 0)
