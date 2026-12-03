#!/usr/bin/env python3
"""Regenerate the three results figures of the paper in the body typeface.

The paper body is set in STIX (cas-sc loads the stix package), so every label
inside these figures uses STIXGeneral and STIX math. Data, layout and the
CVD-safe palette (blue = BridgeSentry / grounded, orange = ItyFuzz / random)
are the same as in the frozen scripts that first produced them:
  experiments/official_20261128_results_figs/make_figures.py
  experiments/official_20261128_a7_survival/make_figure.py
This script reads only committed experiment data and writes nothing into the
frozen experiment directories.

Usage: python3 scripts/figures/make_paper_figures.py <repo_root> [paper_dir]
"""
import csv, glob, json, os, sys
import numpy as np
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
from matplotlib.patches import Patch

REPO = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else ".")
E = os.path.join(REPO, "experiments")
OUTS = [os.path.join(REPO, "latex")] + ([sys.argv[2]] if len(sys.argv) > 2 else [])

BLUE, ORANGE, GRAY, INK = "#3B6EA5", "#D17B3A", "#CBD2D9", "#222222"
plt.rcParams.update({
    "font.family": "STIXGeneral", "mathtext.fontset": "stix", "font.size": 9,
    "axes.edgecolor": "#555555", "axes.linewidth": 0.8, "xtick.color": INK,
    "ytick.color": INK, "text.color": INK, "axes.labelcolor": INK,
})

def save(fig, name):
    for d in OUTS:
        fig.savefig(os.path.join(d, name), dpi=300)
    plt.close(fig)

ORDER = ["polynetwork", "qubit", "nomad", "ronin_2024", "feg_bridge_2024", "crosscurve", "verus"]
LAB = {"polynetwork": "PolyNetwork", "qubit": "Qubit", "nomad": "Nomad",
       "ronin_2024": "Ronin (2024)", "feg_bridge_2024": "FEG SmartBridge",
       "crosscurve": "CrossCurve", "verus": "Verus"}

# ---- Figure: RQ2, BridgeSentry (random seeds) vs ItyFuzz, valid runs of 20 ----
def bs_random_valid(b):
    fs = glob.glob(E + "/official_20261114_a1_hpc/official_runs/%s/vulnerable/random/seed_*.json" % b)
    return sum(1 for f in fs if (json.load(open(f)).get("valid_exploits") or 0) > 0)

ity = {}
for r in csv.DictReader(open(E + "/official_20261120_ityfuzz_hpc/summary_ityfuzz_vuln.csv")):
    if r["fixture"] != "fixture":
        ity[r["fixture"]] = int(r["detected"].split("/")[0])
rq2 = [(LAB[b], bs_random_valid(b), ity.get(b, 0)) for b in ORDER]

fig, ax = plt.subplots(figsize=(3.4, 3.0))
y = np.arange(len(rq2))[::-1]; h = 0.38
bs = [r[1] for r in rq2]; it = [r[2] for r in rq2]
ax.barh(y + h/2 + 0.02, bs, height=h, color=BLUE, label="BridgeSentry (Ours)", zorder=3)
ax.barh(y - h/2 - 0.02, it, height=h, color=ORANGE, label="ItyFuzz", zorder=3)
for yi, v in zip(y + h/2 + 0.02, bs):
    ax.text(v + 0.3, yi, str(v), va="center", ha="left", fontsize=8.5)
for yi, v in zip(y - h/2 - 0.02, it):
    ax.text(v + 0.3, yi, str(v), va="center", ha="left", fontsize=8.5)
ax.set_yticks(y); ax.set_yticklabels([r[0] for r in rq2], fontsize=9)
ax.set_xlim(0, 22); ax.set_xticks([0, 5, 10, 15, 20]); ax.tick_params(axis="x", labelsize=9)
ax.set_xlabel("Valid-exploit runs (of 20)", fontsize=9)
ax.grid(axis="x", ls=":", lw=0.5, color="#bbbbbb", zorder=0)
for s in ("top", "right"):
    ax.spines[s].set_visible(False)
ax.legend(loc="lower center", bbox_to_anchor=(0.5, 1.0), ncol=2, frameon=False,
          handlelength=1.1, columnspacing=1.0, fontsize=8.5)
fig.tight_layout(pad=0.4)
save(fig, "fig_rq2_reconstruction.png")
print("RQ2:", rq2)

# ---- Figure: seed-action resolution, ungrounded (C3) vs grounded (C3b), no_rag ----
def sem(path):
    s = json.load(open(path)).get("semantic_resolution") or {}
    return s.get("actions_resolved"), s.get("actions_total")
REG = ["ronin_2024", "feg_bridge_2024", "crosscurve", "verus", "polynetwork"]
res = []
for b in REG:
    u = E + "/official_20261115_c3_hpc/vulnerable/no_rag/official_runs/%s/vulnerable/llm/seed_1042.json" % b
    g = E + "/official_20261118_c3b_hpc/vulnerable/no_rag/official_runs/%s/vulnerable/llm/seed_1042.json" % b
    res.append((LAB[b],) + sem(u) + sem(g))

fig, ax = plt.subplots(figsize=(3.4, 2.7))
x = np.arange(len(res)); w = 0.38
for i, (lab, ur, ut, gr, gt) in enumerate(res):
    ax.bar(x[i] - w/2 - 0.02, ur, w, color=BLUE, zorder=3)
    ax.bar(x[i] - w/2 - 0.02, ut - ur, w, bottom=ur, color=GRAY, zorder=3)
    ax.bar(x[i] + w/2 + 0.02, gr, w, color=BLUE, zorder=3)
    ax.bar(x[i] + w/2 + 0.02, gt - gr, w, bottom=gr, color=GRAY, zorder=3)
    ax.text(x[i] - w/2 - 0.02, ut + 1.5, "%d%%" % round(100 * ur / ut), ha="center", fontsize=7.5)
    ax.text(x[i] + w/2 + 0.02, gt + 1.5, "100%", ha="center", fontsize=7.5)
ax.set_xticks(x); ax.set_xticklabels([r[0].replace(" ", "\n") for r in res], fontsize=7.5)
ax.tick_params(axis="y", labelsize=8.5)
ax.set_ylabel("Scenario actions", fontsize=9)
ax.set_ylim(0, max(r[2] for r in res) * 1.20)
ax.grid(axis="y", ls=":", lw=0.5, color="#bbbbbb", zorder=0)
for s in ("top", "right"):
    ax.spines[s].set_visible(False)
ax.legend(handles=[Patch(color=BLUE, label="resolved to a fixture call"),
                   Patch(color=GRAY, label="unresolved")],
          fontsize=7.5, loc="upper center", ncol=2, frameon=True, framealpha=0.95,
          edgecolor="none", bbox_to_anchor=(0.5, 1.13))
fig.tight_layout(pad=0.4)
save(fig, "fig_seed_resolution.png")
print("RES:", res)

# ---- Figure: survival of time to first valid exploit, random vs grounded ----
BUDGET = 300.0
RANDOM = E + "/official_20261114_a1_hpc/official_runs/{b}/vulnerable/random/seed_*.json"
GROUND = E + "/official_20261118_c3b_hpc/vulnerable/no_rag/official_runs/{b}/vulnerable/llm/seed_*.json"
INCIDENTS = [("feg_bridge_2024", "FEG SmartBridge"), ("polynetwork", "PolyNetwork")]
# legend placed in each panel's empty region so it does not hide a curve
LEGEND_AT = {"feg_bridge_2024": dict(loc="center left", bbox_to_anchor=(0.06, 0.45)),
             "polynetwork": dict(loc="center right", bbox_to_anchor=(0.98, 0.55))}
# (the caption states that the grounded seeds use no retrieval)

def ttves(pattern, b):
    out = []
    for f in sorted(glob.glob(pattern.format(b=b))):
        d = json.load(open(f)); t = d.get("first_valid_exploit_s")
        out.append(float(t) if (t is not None and d.get("valid_exploits", 0) and float(t) <= BUDGET) else None)
    return out

def km(times):
    n = len(times); ev = sorted(t for t in times if t is not None)
    xs, ys, solved = [1e-4], [1.0], 0
    for t in ev:
        xs += [t, t]; ys += [(n - solved) / n]; solved += 1; ys += [(n - solved) / n]
    xs += [BUDGET]; ys += [(n - solved) / n]
    return np.array(xs), np.array(ys), n, solved

fig, axes = plt.subplots(1, 2, figsize=(7.0, 2.9), sharey=True)
surv = []
for ax, (b, title) in zip(axes, INCIDENTS):
    for pat, label, color, ls in [(RANDOM, "Random seeds", ORANGE, "-"),
                                   (GROUND, "Grounded seeds", BLUE, "--")]:
        xs, ys, n, solved = km(ttves(pat, b))
        ax.step(xs, ys, where="post", color=color, ls=ls, lw=2.0, label="%s (%d/%d)" % (label, solved, n))
        surv.append((title, label, solved, n))
    ax.set_xscale("log"); ax.set_xlim(1e-3, BUDGET); ax.set_ylim(-0.03, 1.03)
    ax.set_title(title, fontsize=10.5)
    ax.set_xlabel("Time to first valid exploit (s, log scale)", fontsize=9)
    ax.grid(True, which="both", ls=":", lw=0.5, alpha=0.6)
    ax.tick_params(labelsize=8.5)
    ax.legend(fontsize=8, framealpha=0.95, **LEGEND_AT[b])
axes[0].set_ylabel("Runs without a valid exploit", fontsize=9)
fig.tight_layout()
save(fig, "fig_survival_ttve.png")
print("SURV:", surv)
print("outputs:", OUTS)
