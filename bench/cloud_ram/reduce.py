"""Recompute the Windows release benchmark from the CI JSON/CSVs in a dedicated output directory.
Usage: python reduce.py PATH_TO_EXTRACTED_ARTIFACTS. Only measured descendants with valid creation-time lineage enter corrected tree sums; root results are unchanged.
"""
from pathlib import Path
import csv, json, statistics, math, sys, hashlib, collections
from statistics import median
root=Path(sys.argv[1])
MiB=1048576
by=collections.defaultdict(list); docs={}; allrows=[]
for file in sorted(root.glob("report-rep*.json")):
    d=json.loads(file.read_text("utf-8"));docs[d["host"]["rep"]]=d
for file in sorted(root.glob("samples-rep*.csv")):
    with file.open("r",encoding="utf-8",newline="") as f:
        for x in csv.DictReader(f):
            allrows.append(x.copy())
            for k in ("rep","tick","pid","ppid","root","start100","cpu100","pf","ws","pws","private","threads","handles","gdi","user","complete_members","ui_ready","visible_widget","dashboard_visible","modal_visible","avail_phys"):
                x[k]=int(x[k]) if x[k]!="" else None
            x["sec"]=float(x["sec"]);x["since_launch"]=float(x["since_launch"])
            by[x["rep"],x["case"],x["phase"]].append(x)
def q(v,f):
    w=sorted(x for x in v if x is not None)
    if not w:return None
    d=(len(w)-1)*f;l=math.floor(d);return w[l]+(d-l)*(w[min(l+1,len(w)-1)]-w[l])
def med(v):return q(v,.5)
def r(x):return None if x is None else round(x,5)
def rng(v):
    v=[n for n in v if n is not None]
    return [r(med(v)),r(min(v)),r(max(v))] if v else [None,None,None]
checks=[];output={};accepted_rows=[];lineage_counts=collections.Counter();reject_ids=set()
def valid_rows(rowset):
    """Toolhelp PPID can refer to an older, unrelated child of a reused pid.
    Require a complete chain to the sampled root, with non-decreasing creation FILETIMEs.
    Never count an inaccessible, ambiguous or prior-generation PID as a descendant.
    """
    idx={x["pid"]:x for x in rowset}; roots=[x for x in rowset if x["root"]]
    if len(roots)!=1:return []
    rootpid=roots[0]["pid"];good={rootpid:True}
    def ok(p,stack):
        if p in good:return good[p]
        if p in stack or p not in idx:return False
        x=idx[p];parent=idx.get(x["ppid"])
        good[p]=bool(parent is not None and x["start100"]>=parent["start100"] and ok(x["ppid"],stack|{p}))
        return good[p]
    kept=[x for x in rowset if ok(x["pid"],set())]
    for x in rowset:
        if not good.get(x["pid"],False):
            lineage_counts[(x["rep"],x["case"],x["phase"])]+=1
            reject_ids.add((x["rep"],x["pid"],x["start100"]))
    for x in kept:
        x["lineage_removed"]=len(rowset)-len(kept)
    return kept
for (rep,case,phase),rows in sorted(by.items()):
    rt=[x for x in rows if x["root"]==1]
    if not rt:continue
    ys=collections.defaultdict(list)
    for x in rows:ys[x["tick"]].append(x)
    # Reproduce the original collector's tree arithmetic separately, then correct its raw ancestry.
    original_tree=[sum(x["private"] for x in group)/MiB for group in ys.values() if all(z["complete_members"] for z in group)]
    original_tree_stats=[r(q(original_tree,.5)),r(q(original_tree,.95)),r(max(original_tree)) if original_tree else None]
    ys={i:valid_rows(g) for i,g in ys.items()}
    rows=[x for group in ys.values() for x in group];accepted_rows.extend(rows)
    checks.append((len({x["start100"] for x in rt})==1 and len({x["pid"] for x in rt})==1 and len(rt)==len(ys),[rep,case,phase,"unique-root"]))
    checks.append((all(x["ws"]>=0 and x["private"]>=0 and (x["pws"] is None or 0<=x["pws"]<=x["ws"]) for x in rows),[rep,case,phase,"counter-bounds"]))
    checks.append((all(x["tick"]==i for i,x in enumerate(rt)),[rep,case,phase,"tick-continuity"]))
    report=docs[rep]["series"].get(case+"/"+phase)
    ret={"n":len(rt),"span":r(rt[-1]["sec"]-rt[0]["sec"]),"tree_n":sum(x["complete_members"] for x in rt),"ready":sum(x["ui_ready"] for x in rt),
         "widget":sum(x["visible_widget"] for x in rt),"dashboard":sum(x["dashboard_visible"] for x in rt),"modal":sum(x["modal_visible"] for x in rt),
         "root_pid":rt[0]["pid"],"root_start100":rt[0]["start100"],"pws_valid":sum(x["pws"] is not None for x in rt)}
    for k in ("pws","ws","private","handles","threads","gdi","user"):
        factor=MiB if k in ("pws","ws","private") else 1; v=[x[k]/factor for x in rt if x[k] is not None]
        ret[k]=[r(quant) for quant in (q(v,.5),q(v,.95),max(v) if v else None)]
        if report: checks.append((ret[k]==report[k],[rep,case,phase,k]))
    tree=[sum(x["private"] for x in group)/MiB for group in ys.values() if group]
    ret["tree_private"]=[r(q(tree,.5)),r(q(tree,.95)),r(max(tree)) if tree else None]
    if report:checks.append((original_tree_stats==report["tree_private"],[rep,case,phase,"collector-tree-arithmetic-before-lineage-check"]))
    image={}
    for x in rows:
        k=(x["pid"],x["start100"],x["image"]); image.setdefault(k,[]).append(x)
    ret["processes"]=[(k[2],len(g),r(med([x["private"] for x in g])/MiB)) for k,g in image.items()]
    ret["lineage_excluded_rows"]=lineage_counts[(rep,case,phase)]
    if ret["span"]>0:
        t=rt[-1]["sec"]-rt[0]["sec"]; cpusec=(rt[-1]["cpu100"]-rt[0]["cpu100"])/1e7
        ret.update(cpu_s_min=r(cpusec/t*60), cpu_one_core_pct=r(cpusec/t*100), cpu_host_pct=r(cpusec/t*100/docs[rep]["host"]["cpus"]),
                   faults_s=r(((rt[-1]["pf"]-rt[0]["pf"])%2**32)/t))
        if report:
            for a,b in (("faults_s","faults_per_sec"),("cpu_s_min","cpu_s_min"),("cpu_host_pct","cpu_host_pct")):
                checks.append((abs(ret[a]-report[b])<.00002,[rep,case,phase,b]))
        tree_cpu=sum((g[-1]["cpu100"]-g[0]["cpu100"])/1e7 for g in image.values())
        ret["tree_cpu_observed_s_min"]=r(tree_cpu/t*60)
        ret["tree_faults_observed_s"]=r(sum((g[-1]["pf"]-g[0]["pf"])%2**32 for g in image.values())/t)
    if case=="battery" and phase=="idle":
        losses=[(a,b) for a,b in zip(rt,rt[1:]) if a["pws"] is not None and b["pws"] is not None and abs(a["private"]-b["private"])<=.15*MiB and a["pws"]>b["pws"]]
        if losses:
            a,b=max(losses,key=lambda p:p[0]["pws"]-p[1]["pws"])
            ret["largest_pws_fall_stable_commit"]={"ticks":[a["tick"],b["tick"]],"pws":[r(a["pws"]/MiB),r(b["pws"]/MiB)],"private":[r(a["private"]/MiB),r(b["private"]/MiB)],"pf_delta":(b["pf"]-a["pf"])%2**32}
    output[f"{rep}.{case}.{phase}"]=ret
def get(rep,case,phase):
    return output.get(f"{rep}.{case}.{phase}",{})
def series(case,phase):
    ys=[get(i,case,phase) for i in (1,2,3)];ys=[y for y in ys if y and y["n"]>=300];res={"replicates":len(ys)}
    for k in ("pws","ws","private","tree_private","gdi","user","threads","handles"):
        for i,k2 in ((0,"50"),(1,"95"),(2,"peak")):
            res[k+k2]=rng([y[k][i] for y in ys])
    for k in ("cpu_s_min","cpu_host_pct","cpu_one_core_pct","faults_s","tree_cpu_observed_s_min","tree_faults_observed_s"):
        res[k]=rng([y[k] for y in ys])
    res["visible"]=[y["widget"] for y in ys];res["modal"]=[y["modal"] for y in ys];res["dashboard"]=[y["dashboard"] for y in ys]
    return res
agg={s+"."+p:series(s,p) for s,p in (("battery","idle"),("auto_on","idle"),("tray_on","idle"),("auto_off","idle"),("auto_on","post_dashboard_idle"))}
pair={}
for label,ca,pa,cb,pb in (("CUM-BH","auto_on","idle","battery","idle"),("Auto-Tray","auto_on","idle","tray_on","idle"),("On-Off","auto_on","idle","auto_off","idle"),("Dashboard-after-minus-before","auto_on","post_dashboard_idle","auto_on","idle")):
    x={}
    for k in ("pws","ws","private","gdi","user","threads","handles","tree_private"):
        x[k]=[round(aa[k][0]-bb[k][0],5) for i in (1,2,3) for aa,bb in [(get(i,ca,pa),get(i,cb,pb))] if aa.get("n",0)>=300 and bb.get("n",0)>=300 and aa[k][0] is not None and bb[k][0] is not None]
    for k in ("faults_s","cpu_s_min","cpu_host_pct"):
        x[k]=[r(aa[k]-bb[k]) for i in (1,2,3) for aa,bb in [(get(i,ca,pa),get(i,cb,pb))] if aa.get("n",0)>=300 and bb.get("n",0)>=300]
    pair[label]=x
invalid=[k for ok,k in checks if not ok]
result={"series":output,"aggregates":agg,"paired_deltas":pair,"validation":{"checks":len(checks),"invalid":invalid,"collected_process_rows":len(allrows),"verified_process_rows":len(accepted_rows),"excluded_process_rows":len(allrows)-len(accepted_rows),"excluded_unique_process_instances":len(reject_ids)}}
(root/"validated-summary.json").write_text(json.dumps(result,ensure_ascii=False,indent=2),"utf-8")
if allrows:
    with (root/"CodexUsageMonitor-Windows-RAM-samples-2026-12-28.csv").open("w",encoding="utf-8",newline="") as f:
        w=csv.DictWriter(f,fieldnames=list(allrows[0].keys())+["lineage_removed"]);w.writeheader();w.writerows(sorted(accepted_rows,key=lambda x:(x["rep"],x["case"],x["since_launch"],x["phase"],x["tick"],-x["root"],x["pid"])))
print("VALIDATION",result["validation"]); print("PAIRS",json.dumps(pair))
for key,entry in agg.items():
    print("SERIES",key,{k:entry[k] for k in ("replicates","pws50","ws50","private50","tree_private50","cpu_s_min","cpu_host_pct","faults_s","visible","modal")})
for i in docs:
    print("HOST",i,docs[i]["host"]);print("TRIALS",i,docs[i]["trials"])
    if i<=3:print("FALL",i,get(i,"battery","idle").get("largest_pws_fall_stable_commit"))
if 4 in docs:
    for label in ("on_to_off","off_sham"):
        for phase in ("pre_idle","post_idle"):
            print("CONTROL",label,phase,get(4,label,phase))
if invalid:sys.exit(2)
