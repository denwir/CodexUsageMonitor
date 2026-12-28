"""Paired MSVC source baseline vs integrated optimization, disposable GitHub-hosted Windows only.
No personal profile/auth, raw device identifiers, system config changes, captures or other installed apps.
Use from harness checkout: python -u bench/cloud_perf/pair.py <rep> <before.exe> <after.exe> <manifest>
"""
import base64,csv,ctypes as C,hashlib,json,os,platform,sqlite3,statistics
import struct,subprocess as S,sys,tempfile,time,zlib
from ctypes import wintypes as W
from pathlib import Path
from datetime import datetime,timezone

REP=int(sys.argv[1])
assert REP in (1,2,3) and os.name=="nt" and struct.calcsize("P")==8
BASE_EXE, PATCH_EXE, MANIFEST=(Path(x).absolute() for x in sys.argv[2:5])
OUT=Path("bench-output").absolute(); OUT.mkdir(exist_ok=True)
WORK=Path(tempfile.mkdtemp(prefix="paired-perf-"))
MIB=1024**2
def sha(data): return hashlib.sha256(data).hexdigest()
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
    h=find("CodexUsageMonitor.TrayPopup",None)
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
    hw=ui_hwnd(proc.pid,app);wv=int(widget_visible(proc.pid))
    common=dict(rep=REP,case=label,phase=phase,tick=tick,sec=round(now-phase_start,6),since_launch=round(now-launch,6),
                visible_widget=wv,dashboard_visible=int(bool(hw and visible(hw) and app=="cum")),ui_ready=int(bool(hw)),
                modal_visible=int(modal_of(proc.pid)),avail_phys=phys()[1])
    for pid,(ppid,threads,name) in tree.items():
        m=metrics(pid)
        if m is None:continue
        vals.append(dict(common,**m,pid=pid,ppid=ppid,threads=threads,image=name,root=int(pid==proc.pid)))
    if not any(r["root"] for r in vals):raise RuntimeError("root counters unavailable")
    # Toolhelp parent PIDs can be reused: require every child's birth time >= the
    # currently observed parent's birth time. Do not retain older unrelated processes.
    by_pid={r["pid"]:r for r in vals}; keep={proc.pid}; n_prev=-1
    while n_prev!=len(keep):
        n_prev=len(keep)
        for r in vals:
            par=by_pid.get(r["ppid"])
            if par and par["pid"] in keep and r["start100"]>=par["start100"]:
                keep.add(r["pid"])
    filtered=[r for r in vals if r["pid"] in keep]
    for r in filtered:r["complete_members"]=int(len(vals)==len(tree))
    detail.extend(filtered)
    return filtered

class TE(C.Structure):
    _fields_=[("size",D),("cnt",D),("tid",D),("pid",D),("base",W.LONG),("delta",W.LONG),("flags",D)]
tf=api(K,"Thread32First",B,[H,C.POINTER(TE)])
tn=api(K,"Thread32Next",B,[H,C.POINTER(TE)])
ot=api(K,"OpenThread",H,[D,B,D])
tt=api(K,"GetThreadTimes",B,[H]+[C.POINTER(UL)]*4)
gd=api(K,"GetThreadDescription",C.c_long,[H,C.POINTER(P)])
lf=api(K,"LocalFree",P,[P])
thread_series={}
def thread_counters(pid):
    h=snap(4,0);vals={}
    if h in (None,P(-1).value):return vals
    e=TE();e.size=C.sizeof(e)
    u=ui_hwnd(pid,"cum");gui_tid=owner(u,C.byref(D())) if u else 0
    try:
        ok=tf(h,C.byref(e))
        while ok:
            if e.pid==pid:
                th=ot(0x0800,False,e.tid)
                if th:
                    try:
                        name=P()
                        desc=None
                        if gd(th,C.byref(name))==0 and name.value:
                            try:desc=C.wstring_at(name)
                            finally:lf(name)
                        cat="gui" if e.tid==gui_tid else ("taskbar-uia" if desc=="taskbar-uia" else None)
                        if cat:
                            a,b,c,d=UL(),UL(),UL(),UL()
                            if tt(th,C.byref(a),C.byref(b),C.byref(c),C.byref(d)):
                                vals[cat]=(e.tid,a.value,c.value+d.value)
                    finally:close(th)
            ok=tn(h,C.byref(e))
    finally:close(h)
    return vals

def timed(proc,app,label,phase,launch,duration):
    measure=phase in ("idle","post_dashboard_idle")
    t0=time.perf_counter();tc0=thread_counters(proc.pid) if measure else {}
    rows=[]; start=time.perf_counter()
    for i in range(duration+1):
        time.sleep(max(0,start+i-time.perf_counter()))
        rows.extend(gather(proc,app,label,phase,i,start,launch))
    if measure:
        tc1=thread_counters(proc.pid);dt=time.perf_counter()-t0
        thread_series[label+"/"+phase]={k:round((tc1[k][2]-a[2])/10_000_000/dt/os.cpu_count()*100,7) for k,a in tc0.items()
            if k in tc1 and a[:2]==tc1[k][:2] and tc1[k][2]>=a[2]}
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
    s=stats(rows);s["stable_thread_cpu_host_pct"]=thread_series.get(label+"/"+phase,{});summaries[label+"/"+phase]=s
    print("SERIES "+label+"/"+phase+" "+json.dumps(s,separators=(",",":")),flush=True)

def widget_hwnd(pid):
    bar=find("Shell_TrayWnd",None)
    for h in (find("STATIC","Codex Usage Widget"),findex(bar,None,"STATIC","Codex Usage Widget") if bar else None):
        if h and proc_of(h)==pid:return h
    return None

fg=api(U,"GetForegroundWindow",H,[])
setfg=api(U,"SetForegroundWindow",B,[H])
rect_api=api(U,"GetWindowRect",B,[H,C.POINTER(W.RECT)])
qimage=api(K,"QueryFullProcessImageNameW",B,[H,D,W.LPWSTR,C.POINTER(D)])
key=api(U,"keybd_event",None,[W.BYTE,W.BYTE,D,SZ])
def fg_type(sentinels):
    h=fg()
    if not h:return "none"
    for label,known in sentinels.items():
        if h==known:return label
    root=Path(os.environ["SystemRoot"]).absolute()
    pid=proc_of(h)
    p=op(0x1000,False,pid)
    if not p:return "other"
    try:
        n=D(32768); b=C.create_unicode_buffer(n.value)
        if not qimage(p,0,b,C.byref(n)):return "other"
        image=Path(b.value)
        try:rel=image.relative_to(root)
        except ValueError:return "other"
        if len(rel.parts)>1 and rel.parts[0].lower()=="systemapps":
            name=image.name.lower()
            if name=="startmenuexperiencehost.exe":return "start"
            if name in ("searchhost.exe","searchapp.exe"):return "search"
            if name=="shellexperiencehost.exe":return "shell"
        if image.name.lower()=="explorer.exe" and h==find("Shell_TrayWnd",None):return "taskbar"
        return "other"
    finally:close(p)

def chord(*keys):
    for k in keys:key(k,0,0,0)
    for k in reversed(keys):key(k,0,2,0)

def owned_visible_rect(hwnd):
    if not hwnd or not visible(hwnd):return False
    r=W.RECT()
    return bool(rect_api(hwnd,C.byref(r)) and r.right>r.left and r.bottom>r.top)

def observe_until(probe,deadline,period=.02):
    t0=time.perf_counter()
    while True:
        if probe():return round((time.perf_counter()-t0)*1000,2)
        if time.perf_counter()>=deadline:return None
        time.sleep(period)

def open_dashboard(proc,args,folder,env):
    h=ui_hwnd(proc.pid,"cum")
    if not h or visible(h):raise RuntimeError("no owned hidden dashboard at open")
    t0=time.perf_counter()
    second=S.Popen(args,cwd=folder,env=env,stdin=S.DEVNULL,stdout=S.DEVNULL,stderr=S.DEVNULL)
    try:
        lat0=time.perf_counter(); lat=observe_until(lambda:owned_visible_rect(h) and not modal_of(proc.pid),t0+8,.01)
        lat=round(lat+(lat0-t0)*1000,2) if lat is not None else None
        second.wait(timeout=10)
        if lat is None or second.returncode!=0 or proc.poll() is not None or not visible(h):
            raise RuntimeError("secondary launch failed to open original HWND")
        return {"hwnd_visible_ms_since_secondary_launch":lat,
                "helper_returncode":second.returncode}
    finally:
        if second.poll() is None:second.kill();second.wait(timeout=3)
def close_dashboard(proc):
    h=ui_hwnd(proc.pid,"cum")
    if not h or not visible(h) or not post(h,0x0010,0,0):raise RuntimeError("dashboard close request failed")
    lat=observe_until(lambda:not visible(h),time.perf_counter()+5)
    if lat is None or proc.poll() is not None:raise RuntimeError("same-process dashboard did not hide")
    return lat

SENTINEL=r'''
using System; using System.Windows.Forms;
class PerfSentinel {
 [STAThread] static void Main(string[] args) {
  if(args.Length!=1 || (args[0]!="A" && args[0]!="B"))return;
  Application.EnableVisualStyles();
  Application.Run(new Form { Text="CI PERF Sentinel "+args[0], Width=400,Height=260,
      StartPosition=FormStartPosition.CenterScreen, ShowInTaskbar=true });
 }
}
'''
def make_sentinel():
    p=WORK/"sentinel.cs";p.write_text(SENTINEL,"utf-8");e=WORK/"sentinel.exe"
    csc=Path(os.environ["SystemRoot"])/"Microsoft.NET/Framework64/v4.0.30319/csc.exe"
    S.run([str(csc),"/nologo","/optimize+","/target:winexe","/platform:x64",
           "/r:System.Windows.Forms.dll","/r:System.Drawing.dll","/out:"+str(e),str(p)],check=True,timeout=45)
    return e
def shell_stress(proc,env,folder,sentinel):
    """Native input only on this disposable interactive VM. No raw image/path/title stored.
    Visibility means HWND visible and nonempty rect, not compositor screenshot proof.
    Skip any shell action without a known starting foreground; never claim it occurred.
    """
    apps=[];known={};result=[]
    if not desktop()["can_try_dashboard"]:return [{"status":"skipped_no_interactive_desktop"}]
    try:
        for x in ("A","B"):
            child=S.Popen([str(sentinel),x],cwd=folder,env=env,stdin=S.DEVNULL,stdout=S.DEVNULL,stderr=S.DEVNULL)
            apps.append(child)
            h=None
            deadline=time.perf_counter()+5
            while time.perf_counter()<deadline:
                h=find(None,"CI PERF Sentinel "+x)
                if h and proc_of(h)==child.pid and visible(h):break
                h=None;time.sleep(.05)
            if not h:return [{"status":"skipped_sentinel_not_visible"}]
            known[x]=h
        def focus(x):
            setfg(known[x]);return observe_until(lambda:fg_type(known)==x,time.perf_counter()+1) is not None
        def window_sample(t0,phase,items,duration):
            while time.perf_counter()-t0<duration:
                items.append(dict(sec=round(time.perf_counter()-t0,4),phase=phase,fg=fg_type(known),
                    widget_hwnd_visible=bool(owned_visible_rect(widget_hwnd(proc.pid))),
                    dashboard_hwnd_visible=bool(owned_visible_rect(ui_hwnd(proc.pid,"cum")))))
                time.sleep(.10)
        for label,target,keys in (("Start","start",(0x5b,)),("Search","search",(0x5b,0x53)),("AltTab","B",(0x12,0x09))):
            items=[];c={"scenario":label,"samples":items}
            result.append(c)
            if target=="B":focus("B")
            if not focus("A"):
                c["status"]="skipped_foreground_not_controlled";continue
            if not owned_visible_rect(widget_hwnd(proc.pid)):
                c["status"]="skipped_no_visible_widget_before_input";continue
            window_sample(time.perf_counter(),"before",items,.8)
            chord(*keys)
            window_sample(time.perf_counter(),"open",items,3)
            c["foreground_verified"]=any(r["fg"]==target for r in items if r["phase"]=="open")
            if target=="B":
                c["close_route"]="AltTab_to_A"
                if fg_type(known)=="B":chord(0x12,0x09)
            elif fg_type(known) in ("start","search","shell","taskbar"):
                c["close_route"]="Escape_without_click"
                chord(0x1b)
            else:
                c["close_route"]="unknown_or_already_closed"
            window_sample(time.perf_counter(),"after",items,5)
            after=[r for r in items if r["phase"]=="after"]
            c["returned_to_A"]=any(r["fg"]=="A" for r in after)
            c["visible_end"]=bool(after and after[-1]["widget_hwnd_visible"])
            c["hidden_samples"]={ph:sum(not r["widget_hwnd_visible"] for r in items if r["phase"]==ph) for ph in ("before","open","after")}
            c["status"]="opened_and_returned_verified" if c["foreground_verified"] and c["returned_to_A"] else "input_transition_not_fully_verified"
    finally:
        for child in apps:
            h=next((v for v in known.values() if proc_of(v)==child.pid),None)
            if child.poll() is None:
                if h:post(h,0x10,0,0)
                try:child.wait(timeout=3)
                except S.TimeoutExpired:child.kill();child.wait(timeout=3)
    return result

def run_case(label,binary,fixture,sentinel):
    folder=WORK/label;folder.mkdir()
    ready=folder/"fixture-count";env=scoped_env(folder,ready);cfg=folder/"profile.toml"
    cfg.write_text("[ui]\nmode=\"auto\"\nlocale=\"en-US\"\n[provider]\nexecutable="+json.dumps(str(fixture))+
                   "\n[general]\nnotifications=false\nautostart=false\nportable=true\n[history]\nenabled=true\n",encoding="utf-8")
    args=[str(binary),"--tray","--portable",str(cfg)]
    meta=trials[label]={"ready":False,"desktop":desktop(),"binary_sha256":sha(binary.read_bytes()),"dashboard_openings":[]}
    launch=time.perf_counter()
    proc=S.Popen(args,cwd=folder,env=env,stdin=S.DEVNULL,stdout=S.DEVNULL,stderr=S.DEVNULL)
    try:
        early=[]
        for i in range(26):
            time.sleep(max(0,launch+i-time.perf_counter()))
            early.extend(gather(proc,"cum",label,"startup",i,launch,launch))
            if ui_hwnd(proc.pid,"cum") and ready.exists():
                meta.update(ready=True,seconds_to_observed_ready=round(time.perf_counter()-launch,4));break
        if early:record(label,"startup",early)
        if not meta["ready"]:raise RuntimeError("missing app readiness / fixture")
        warm=timed(proc,"cum",label,"warm",launch,60);record(label,"warm",warm)
        base=timed(proc,"cum",label,"idle",launch,300);record(label,"idle",base)
        meta["fixture_reads"]=int(ready.read_text(encoding="utf-8-sig"))
        meta["history"]=dbinfo(folder)
        meta["expected_history_ok"]=bool((meta["history"]["rows"] or 0)>=2)
        if not meta["desktop"]["can_try_dashboard"]:raise RuntimeError("not a verified interactive shell desktop")
        if any(x["dashboard_visible"] or x["modal_visible"] for x in base if x["root"]):raise RuntimeError("unexpected visible dashboard or dialog during idle")
        opening=open_dashboard(proc,args,folder,env); opening["kind"]="first"
        opened=timed(proc,"cum",label,"dashboard_open",launch,4);record(label,"dashboard_open",opened)
        if not all(x["dashboard_visible"] for x in opened if x["root"]):raise RuntimeError("first Dashboard did not stay visible")
        opening["close_ms"]=close_dashboard(proc);meta["dashboard_openings"].append(opening)
        cool=timed(proc,"cum",label,"post_warm",launch,60);record(label,"post_warm",cool)
        after=timed(proc,"cum",label,"post_dashboard_idle",launch,300);record(label,"post_dashboard_idle",after)
        # Three reopens after a guaranteed expired grace interleaved with seven warm reopens;
        # equal 1-second visible / 2-second hidden intervals within each warm group.
        for cycle in range(10):
            if cycle in (5,9):
                time.sleep(30)
            opening=open_dashboard(proc,args,folder,env)
            opening["kind"]="expired" if cycle in (0,5,9) else "warm"
            opening["cycle"]=cycle+1
            r=timed(proc,"cum",label,"reopen%02d"%cycle,launch,1);record(label,"reopen%02d"%cycle,r)
            if not all(x["dashboard_visible"] for x in r if x["root"]):raise RuntimeError("reopen did not stay visible")
            opening["close_ms"]=close_dashboard(proc)
            meta["dashboard_openings"].append(opening)
            time.sleep(2)
        end=timed(proc,"cum",label,"final_cooldown",launch,35);record(label,"final_cooldown",end)
        final=timed(proc,"cum",label,"final_idle",launch,20);record(label,"final_idle",final)
        meta["shell_trials"]=shell_stress(proc,env,folder,sentinel)
        meta["history_after"]=dbinfo(folder)
        meta["reads_after"]=int(ready.read_text(encoding="utf-8-sig"))
    finally:
        if proc.poll() is None:
            h=ui_hwnd(proc.pid,"cum")
            if h:post(h,0x0111,1004,0)
            try:proc.wait(timeout=4)
            except S.TimeoutExpired:proc.kill();proc.wait(timeout=3)
        meta["final_exit_code"]=proc.returncode
        # The synthetic provider should exit when its owned stdio closes.
        children={(r["pid"],r["start100"]) for r in detail if r["case"]==label and not r["root"]}
        def still_present(p,birth):
            m=metrics(p)
            return m is not None and m["start100"]==birth
        deadline=time.perf_counter()+2
        while children and any(still_present(*x) for x in children) and time.perf_counter()<deadline:
            time.sleep(.1)
        meta["observed_live_descendants_after_exit"]=sum(still_present(*x) for x in children)
        print("CASEMETA "+label+" "+json.dumps({k:v for k,v in meta.items() if k!="shell_trials"},separators=(",",":")),flush=True)

def save():
    p=OUT/("samples-rep%d.csv"%REP)
    with p.open("w",encoding="utf-8",newline="") as out:
        w=csv.DictWriter(out,fieldnames=FIELDS,lineterminator="\n");w.writeheader();w.writerows(detail)
    dossier={"host":host,"trials":trials,"series":summaries}
    writejson("report-rep%d.json"%REP,dossier)
    for path in (p,OUT/("report-rep%d.json"%REP)):
        data=path.read_bytes();s=base64.b64encode(zlib.compress(data,9)).decode()
        print("BDIG",path.name,sha(data),len(data),len(s))
        for i in range(0,len(s),1400):print("BCHUNK",path.name,i,s[i:i+1400])

def main():
    global host
    if not (os.environ.get("GITHUB_ACTIONS")=="true" and os.environ.get("RUNNER_OS")=="Windows"
            and os.environ.get("GITHUB_REPOSITORY")=="denwir/CodexUsageMonitor"
            and os.environ.get("GITHUB_REF")=="refs/heads/bench/perf-integration-20261228"
            and (os.environ.get("ImageVersion") or os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted")):
        raise RuntimeError("only the approved disposable GitHub runner/benchmark branch is supported")
    pin=json.loads(MANIFEST.read_text("utf-8"))
    tot,free,load=phys()
    host={"rep":REP,"start_utc":datetime.now(timezone.utc).isoformat(),"windows":platform.platform(),"build":sys.getwindowsversion().build,"python":sys.version.split()[0],
          "cpus":os.cpu_count(),"total_physical_bytes":tot,"initial_available_bytes":free,"desktop":desktop(),
          "runner_image":os.getenv("ImageOS"),"image_version":os.getenv("ImageVersion"),"run_id":os.getenv("GITHUB_RUN_ID"),
          "sha":os.getenv("GITHUB_SHA"),"pins":pin,
          "baseline_binary_sha256":sha(BASE_EXE.read_bytes()),"patched_binary_sha256":sha(PATCH_EXE.read_bytes()),
          "schema":"v2: bytes; CPU = cumulative 100 ns units; pf = all cumulative faults, not hard faults; x64 PROCESS_MEMORY_COUNTERS_EX2"}
    print("HOST "+json.dumps(host),flush=True)
    fixture=make_fixture();sentinel=make_sentinel();errs=[]
    order=["baseline","patched"] if REP!=2 else ["patched","baseline"]
    for label in order:
        binary=BASE_EXE if label=="baseline" else PATCH_EXE
        print("BEGIN "+label,flush=True)
        try:run_case(label,binary,fixture,sentinel)
        except Exception as exc:
            trials.setdefault(label,{})["error"]=type(exc).__name__+": "+str(exc);errs.append(label)
            print("CASE_ERROR",label,trials[label]["error"],flush=True)
    for label,m in trials.items():
        for phase in ("idle","post_dashboard_idle"):
            s=summaries.get(label+"/"+phase,{})
            if not (m.get("ready") and s.get("n")==301 and s.get("root_pws_valid_n")==301 and m.get("expected_history_ok")
                    and s.get("widget_visible_n")==301 and s.get("dashboard_visible_n")==0 and s.get("modal_visible_n")==0
                    and 299<=s.get("span_sec",0)<=302):
                errs.append(label+"/"+phase)
        if len(m.get("dashboard_openings",[]))!=11:errs.append(label+"/openings")
        if m.get("final_exit_code")!=0 or m.get("observed_live_descendants_after_exit")!=0:errs.append(label+"/shutdown")
    print("VALIDATION_ISSUES",errs);return bool(errs)
if __name__=="__main__":
    try: failed=main()
    finally: save()
    sys.exit(1 if failed else 0)
