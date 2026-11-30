#!/usr/bin/env python3
"""Held-out ZetaChain campaign: per-configuration outcomes and the tests fixed in
docs/heldout_zetachain_protocol.md (log-rank on time to first valid exploit, censored
at the 300 s budget; Fisher exact on valid-exploit runs; 95% Clopper-Pearson intervals;
patched-variant alerts). Standard library only. Usage: python3 heldout_analysis.py
(reads <this dir>/{random,gptoss,deepseek}/*_s*.json)."""
import glob, json, math, os

HERE = os.path.dirname(os.path.abspath(__file__))
BUDGET = 300.0
CONFIGS = [("random", "random seeds"), ("gptoss", "grounded gpt-oss-120b, no_rag"),
           ("deepseek", "grounded DeepSeek-V3, no_rag")]

def runs(cfg, var):
    return [json.load(open(f)) for f in sorted(glob.glob(f"{HERE}/{cfg}/{var}_s*.json"))]

def _ibeta(a, b, x):
    if x <= 0: return 0.0
    if x >= 1: return 1.0
    lb = math.lgamma(a) + math.lgamma(b) - math.lgamma(a + b)
    front = math.exp(a * math.log(x) + b * math.log(1 - x) - lb)
    def cf(a, b, x):
        c, d = 1.0, 1 - (a + b) * x / (a + 1)
        d = 1 / (d if abs(d) > 1e-300 else 1e-300); h = d
        for m in range(1, 300):
            for aa in (m * (b - m) * x / ((a + 2*m - 1) * (a + 2*m)),
                       -(a + m) * (a + b + m) * x / ((a + 2*m) * (a + 2*m + 1))):
                d = 1 + aa * d; d = 1 / (d if abs(d) > 1e-300 else 1e-300)
                c = 1 + aa / c; c = c if abs(c) > 1e-300 else 1e-300
                h *= d * c
            if abs(d * c - 1) < 1e-13: break
        return h
    return front * cf(a, b, x) / a if x < (a + 1) / (a + b + 2) else 1 - front * cf(b, a, 1 - x) / b

def _inv(p, a, b):
    lo, hi = 0.0, 1.0
    for _ in range(200):
        mid = (lo + hi) / 2
        lo, hi = (mid, hi) if _ibeta(a, b, mid) < p else (lo, mid)
    return (lo + hi) / 2

def clopper_pearson(x, n, alpha=0.05):
    return (0.0 if x == 0 else _inv(alpha / 2, x, n - x + 1),
            1.0 if x == n else _inv(1 - alpha / 2, x + 1, n - x))

def fisher(a, b, c, d):
    r1, r2, c1, n = a + b, c + d, a + c, a + b + c + d
    lp = lambda k: (math.lgamma(r1+1) + math.lgamma(r2+1) + math.lgamma(c1+1) + math.lgamma(n-c1+1)
                    - math.lgamma(n+1) - math.lgamma(k+1) - math.lgamma(r1-k+1)
                    - math.lgamma(c1-k+1) - math.lgamma(r2-c1+k+1))
    obs = lp(a)
    return min(1.0, sum(math.exp(lp(k)) for k in range(max(0, c1 - r2), min(r1, c1) + 1)
                        if lp(k) <= obs + 1e-9))

def ttve(ds):
    return [((float(d["first_valid_exploit_s"]), 1) if d.get("first_valid_exploit_s") is not None
             and (d.get("valid_exploits") or 0) > 0 else (BUDGET, 0)) for d in ds]

def logrank(a, b):
    O = Ex = V = 0.0
    for t in sorted({t for t, e in a + b if e}):
        na = sum(x >= t for x, _ in a); nb = sum(x >= t for x, _ in b)
        da = sum(x == t and e for x, e in a); dd = da + sum(x == t and e for x, e in b); n = na + nb
        O += da; Ex += dd * na / n
        if n > 1: V += dd * (na / n) * (nb / n) * (n - dd) / (n - 1)
    chi = (O - Ex) ** 2 / V
    return chi, math.erfc(math.sqrt(chi / 2))

out = []
vul = {c: runs(c, "vulnerable") for c, _ in CONFIGS}
for cfg, label in CONFIGS:
    for var in ("vulnerable", "patched"):
        ds = runs(cfg, var); n = len(ds)
        valid = sum((d.get("valid_exploits") or 0) > 0 for d in ds)
        alert = sum((d.get("candidates_total") or 0) > 0 for d in ds)
        rc_bad = sum(open(f).read().strip() != "0" for f in glob.glob(f"{HERE}/{cfg}/{var}_s*.rc"))
        ft = sorted(float(d["first_valid_exploit_s"]) for d in ds if d.get("first_valid_exploit_s") is not None)
        lo, hi = clopper_pearson(valid, n)
        med = f"{ft[len(ft)//2]:.4f} s" if valid > n / 2 else ">300 s (censored)"
        out.append(f"{label:32s} {var:10s} valid {valid:2d}/{n}  alert {alert:2d}/{n}  rc!=0 {rc_bad}  "
                   f"95% CI [{lo:.3f}, {hi:.3f}]  median TTVE {med}")
out.append("")
r = vul["random"]; rv = sum((d.get("valid_exploits") or 0) > 0 for d in r)
for cfg, label in CONFIGS[1:]:
    g = vul[cfg]; gv = sum((d.get("valid_exploits") or 0) > 0 for d in g)
    chi, p_lr = logrank(ttve(g), ttve(r))
    p_f = fisher(gv, len(g) - gv, rv, len(r) - rv)
    out.append(f"H1 {label} vs random: log-rank chi2={chi:.2f} p={p_lr:.2e} (Holm x2: {min(1, 2*p_lr):.2e}); "
               f"Fisher exact p={p_f:.2e} (Holm x2: {min(1, 2*p_f):.2e})")
pal = sum((d.get("candidates_total") or 0) > 0 for c, _ in CONFIGS for d in runs(c, "patched"))
pn = sum(len(runs(c, "patched")) for c, _ in CONFIGS)
out.append(f"patched-variant alert runs: {pal} / {pn}")
txt = "\n".join(out)
print(txt)
open(f"{HERE}/stats.txt", "w").write(txt + "\n")
