import glob, json, math, os
BUD = 300.0
BASE = "/mnt/d/HK1_2026-2027/NT505/BridgeSentry/experiments"
INCS = {
  "zetachain": BASE + "/official_20261128_heldout_zetachain",
  "lifi":      BASE + "/official_20261201_heldout_lifi",
  "hyperbridge": BASE + "/official_20261201_heldout_hyperbridge",
}
CFGS = ["random", "gptoss", "deepseek"]

def runs(d, var):
    return [json.load(open(f)) for f in sorted(glob.glob(f"{d}/{var}_s*.json"))]

def _ibeta(a,b,x):
    if x<=0: return 0.0
    if x>=1: return 1.0
    lb=math.lgamma(a)+math.lgamma(b)-math.lgamma(a+b)
    f=math.exp(a*math.log(x)+b*math.log(1-x)-lb)
    def cf(a,b,x):
        c=1.0; d=1-(a+b)*x/(a+1); d=1/(d if abs(d)>1e-300 else 1e-300); h=d
        for m in range(1,300):
            for aa in (m*(b-m)*x/((a+2*m-1)*(a+2*m)), -(a+m)*(a+b+m)*x/((a+2*m)*(a+2*m+1))):
                d=1+aa*d; d=1/(d if abs(d)>1e-300 else 1e-300); c=1+aa/c; c=c if abs(c)>1e-300 else 1e-300; h*=d*c
            if abs(d*c-1)<1e-13: break
        return h
    return f*cf(a,b,x)/a if x<(a+1)/(a+b+2) else 1-f*cf(b,a,1-x)/b
def _inv(p,a,b):
    lo,hi=0.0,1.0
    for _ in range(200):
        m=(lo+hi)/2; lo,hi=(m,hi) if _ibeta(a,b,m)<p else (lo,m)
    return (lo+hi)/2
def cp(x,n,al=0.05):
    return (0.0 if x==0 else _inv(al/2,x,n-x+1), 1.0 if x==n else _inv(1-al/2,x+1,n-x))
def fisher(a,b,c,d):
    r1,r2,c1,n=a+b,c+d,a+c,a+b+c+d
    lp=lambda k:(math.lgamma(r1+1)+math.lgamma(r2+1)+math.lgamma(c1+1)+math.lgamma(n-c1+1)
                 -math.lgamma(n+1)-math.lgamma(k+1)-math.lgamma(r1-k+1)-math.lgamma(c1-k+1)-math.lgamma(r2-c1+k+1))
    o=lp(a)
    return min(1.0,sum(math.exp(lp(k)) for k in range(max(0,c1-r2),min(r1,c1)+1) if lp(k)<=o+1e-9))
def ttve(ds):
    return [((float(x["first_valid_exploit_s"]),1) if x.get("first_valid_exploit_s") is not None and (x.get("valid_exploits") or 0)>0 else (BUD,0)) for x in ds]
def logrank(a,b):
    O=E=V=0.0
    for t in sorted({t for t,e in a+b if e}):
        na=sum(x>=t for x,_ in a); nb=sum(x>=t for x,_ in b)
        da=sum(x==t and e for x,e in a); dd=da+sum(x==t and e for x,e in b); n=na+nb
        O+=da; E+=dd*na/n
        if n>1: V+=dd*(na/n)*(nb/n)*(n-dd)/(n-1)
    if V==0: return 0.0,1.0
    chi=(O-E)**2/V; return chi, math.erfc(math.sqrt(chi/2))

for name, d in INCS.items():
    print(f"\n######## {name} ########")
    patched_alert_total=0; patched_n=0
    vuln_valid={}; med={}
    for cfg in CFGS:
        cd=f"{d}/{cfg}"
        if not os.path.isdir(cd): print(f"  {cfg}: MISSING"); continue
        for var in ("vulnerable","patched"):
            ds=runs(cd,var); n=len(ds)
            valid=sum((x.get("valid_exploits") or 0)>0 for x in ds)
            alert=sum((x.get("candidates_total") or 0)>0 for x in ds)
            ft=sorted(float(x["first_valid_exploit_s"]) for x in ds if x.get("first_valid_exploit_s") is not None)
            lo,hi=cp(valid,n) if n else (0,0)
            m=(f"{ft[len(ft)//2]*1000:.1f} ms" if ft and valid>n/2 else ">300s")
            print(f"  {cfg:9s} {var:10s} valid {valid:2d}/{n}  alert {alert:2d}/{n}  CI[{lo:.3f},{hi:.3f}]  medTTVE {m}")
            if var=="vulnerable": vuln_valid[cfg]=(valid,n); med[cfg]=(ft[len(ft)//2] if ft else None)
            if var=="patched": patched_alert_total+=alert; patched_n+=n
    r=vuln_valid.get("random",(0,20))
    for cfg in ("gptoss","deepseek"):
        if cfg in vuln_valid:
            g=vuln_valid[cfg]
            chi,plr=logrank(ttve(runs(f"{d}/{cfg}","vulnerable")), ttve(runs(f"{d}/random","vulnerable")))
            pf=fisher(g[0],g[1]-g[0],r[0],r[1]-r[0])
            print(f"  H1 {cfg} {g[0]}/{g[1]} vs random {r[0]}/{r[1]}: log-rank chi2={chi:.1f} p={plr:.1e}; Fisher p={pf:.1e}; medTTVE={med[cfg]}")
    print(f"  patched-variant ALERT runs: {patched_alert_total}/{patched_n}")
