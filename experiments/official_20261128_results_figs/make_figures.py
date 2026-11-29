# Results figures for the paper, from committed experiment data. One consistent
# CVD-safe palette (validated): blue = BridgeSentry/grounded, orange = ItyFuzz/random.
import json, glob, csv, os
import numpy as np
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
from matplotlib import font_manager

E = "/mnt/d/HK1_2026-2027/NT505/BridgeSentry/experiments"
PAPER = "/mnt/d/HK1_2026-2027/NT505/Paper"
LATEX = "/mnt/d/HK1_2026-2027/NT505/BridgeSentry/latex"
BLUE, ORANGE, GRAY, INK = "#3B6EA5", "#D17B3A", "#CBD2D9", "#222222"
plt.rcParams.update({
    "font.family": "DejaVu Sans", "font.size": 9, "axes.edgecolor": "#555555",
    "axes.linewidth": 0.8, "xtick.color": INK, "ytick.color": INK, "text.color": INK,
    "axes.labelcolor": INK, "svg.fonttype": "none",
})

# chronological incident order and display labels
ORDER = ["polynetwork", "qubit", "nomad", "ronin_2024", "feg_bridge_2024", "crosscurve", "verus"]
LAB = {"polynetwork": "PolyNetwork", "qubit": "Qubit", "nomad": "Nomad",
       "ronin_2024": "Ronin (2024)", "feg_bridge_2024": "FEG SmartBridge",
       "crosscurve": "CrossCurve", "verus": "Verus"}

# ---- data: RQ2 BridgeSentry (random) vs ItyFuzz, valid runs out of 20 --------
def bs_random_valid(b):
    fs = glob.glob(E + "/official_20261114_a1_hpc/official_runs/%s/vulnerable/random/seed_*.json" % b)
    return sum(1 for f in fs if (json.load(open(f)).get("valid_exploits") or 0) > 0), len(fs)

ity = {}
for r in csv.DictReader(open(E + "/official_20261120_ityfuzz_hpc/summary_ityfuzz_vuln.csv")):
    if r["fixture"] == "fixture":
        continue
    ity[r["fixture"]] = int(r["detected"].split("/")[0])

rq2 = []
for b in ORDER:
    v, n = bs_random_valid(b)
    rq2.append((LAB[b], v, ity.get(b, 0)))
with open(E + "/official_20261128_results_figs/rq2_reconstruction.csv", "w", newline="") as fh:
    w = csv.writer(fh); w.writerow(["incident", "bridgesentry_valid_20", "ityfuzz_valid_20"]); w.writerows(rq2)

# ---- data: seed resolution, ungrounded (C3) vs grounded (C3b), no_rag --------
def sem(path):
    d = json.load(open(path)); s = d.get("semantic_resolution") or {}
    return s.get("actions_resolved"), s.get("actions_total")
REG = ["ronin_2024", "feg_bridge_2024", "crosscurve", "verus", "polynetwork"]
res = []
for b in REG:
    u = glob.glob(E + "/official_20261115_c3_hpc/vulnerable/no_rag/official_runs/%s/vulnerable/llm/seed_1042.json" % b)
    g = glob.glob(E + "/official_20261118_c3b_hpc/vulnerable/no_rag/official_runs/%s/vulnerable/llm/seed_1042.json" % b)
    ur, ut = sem(u[0]) if u else (None, None)
    gr, gt = sem(g[0]) if g else (None, None)
    res.append((LAB[b], ur, ut, gr, gt))
with open(E + "/official_20261128_results_figs/seed_resolution.csv", "w", newline="") as fh:
    w = csv.writer(fh); w.writerow(["incident", "ungrounded_resolved", "ungrounded_total", "grounded_resolved", "grounded_total"]); w.writerows(res)

# ===================== Figure 1: RQ2 grouped horizontal bar ===================
fig, ax = plt.subplots(figsize=(3.4, 3.0))
y = np.arange(len(rq2))[::-1]; h = 0.38
labels = [r[0] for r in rq2]; bs = [r[1] for r in rq2]; it = [r[2] for r in rq2]
ax.barh(y + h/2 + 0.02, bs, height=h, color=BLUE, label="BridgeSentry (Ours)", zorder=3)
ax.barh(y - h/2 - 0.02, it, height=h, color=ORANGE, label="ItyFuzz", zorder=3)
for yi, v in zip(y + h/2 + 0.02, bs):
    ax.text(v + 0.3, yi, str(v), va="center", ha="left", fontsize=8, color=INK)
for yi, v in zip(y - h/2 - 0.02, it):
    ax.text(v + 0.3, yi, str(v), va="center", ha="left", fontsize=8, color=INK)
ax.set_yticks(y); ax.set_yticklabels(labels, fontsize=8.5)
ax.set_xlim(0, 22); ax.set_xticks([0, 5, 10, 15, 20])
ax.set_xlabel("Valid-exploit runs (of 20)", fontsize=8.5)
ax.grid(axis="x", ls=":", lw=0.5, color="#bbbbbb", zorder=0)
for s in ("top", "right"):
    ax.spines[s].set_visible(False)
ax.legend(loc="lower center", bbox_to_anchor=(0.5, 1.0), ncol=2, frameon=False, handlelength=1.1, columnspacing=1.0, fontsize=8)
fig.tight_layout(pad=0.4)
fig.savefig(PAPER + "/fig_rq2_reconstruction.png", dpi=300)
fig.savefig(LATEX + "/fig_rq2_reconstruction.png", dpi=300)
print("RQ2:", rq2)

# ===================== Figure 2: seed resolution grouped/stacked ==============
fig, ax = plt.subplots(figsize=(3.4, 2.7))
x = np.arange(len(res)); w = 0.38
for i, (lab, ur, ut, gr, gt) in enumerate(res):
    # ungrounded bar (left): resolved blue + unresolved gray, height = total
    ax.bar(x[i] - w/2 - 0.02, ur, w, color=BLUE, zorder=3)
    ax.bar(x[i] - w/2 - 0.02, ut - ur, w, bottom=ur, color=GRAY, zorder=3)
    # grounded bar (right): all resolved
    ax.bar(x[i] + w/2 + 0.02, gr, w, color=BLUE, zorder=3)
    ax.bar(x[i] + w/2 + 0.02, gt - gr, w, bottom=gr, color=GRAY, zorder=3)
    ax.text(x[i] - w/2 - 0.02, ut + 1.5, "%d%%" % round(100*ur/ut), ha="center", fontsize=7, color=INK)
    ax.text(x[i] + w/2 + 0.02, gt + 1.5, "100%", ha="center", fontsize=7, color=INK)
ax.set_xticks(x); ax.set_xticklabels([r[0].replace(" ", "\n") for r in res], fontsize=7.5)
ax.set_ylabel("Scenario actions", fontsize=8.5)
ax.set_ylim(0, max(r[2] for r in res)*1.20)
ax.grid(axis="y", ls=":", lw=0.5, color="#bbbbbb", zorder=0)
for s in ("top", "right"):
    ax.spines[s].set_visible(False)
from matplotlib.patches import Patch
ax.legend(handles=[Patch(color=BLUE, label="resolved to a fixture call"),
                   Patch(color=GRAY, label="unresolved")],
          fontsize=7, loc="upper center", ncol=2, frameon=True, framealpha=0.95,
          edgecolor="none", bbox_to_anchor=(0.5, 1.13))
fig.tight_layout(pad=0.4)
fig.savefig(PAPER + "/fig_seed_resolution.png", dpi=300)
fig.savefig(LATEX + "/fig_seed_resolution.png", dpi=300)
print("RES:", res)
print("done")
