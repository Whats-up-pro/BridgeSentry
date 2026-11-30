#!/usr/bin/env bash
# Held-out campaign for zetachain_2026 with the cluster build (fuzzer d9cf542,
# solc 0.8.20). $1 selects the config:
#   random   -> random seeds, {vulnerable,patched} x 20 x 300s
#   gptoss   -> gpt-oss-or-grounded/no_rag llm seeds, {vulnerable,patched} x 20 x 300s
#   deepseek -> deepseek-grounded/no_rag llm seeds, same
set -u
CFG="$1"
export PATH=/root/.local/solc0820:$PATH
REPO=/mnt/d/HK1_2026-2027/NT505/BridgeSentry
SC=/mnt/c/Users/Admin/AppData/Local/Temp/claude/8a86b0ff59e97214/da9d8331-f2fe-435a-9476-d57469ed07c9/scratchpad
export REPO BIN=$SC/hpcbin/bridgesentry-fuzzer
cd "$REPO" || exit 2
E=$REPO/experiments/official_20261128_heldout_zetachain
OUT=$E/$CFG; mkdir -p "$OUT"
case "$CFG" in
  random)   MODE=random; strict=0; SEEDDIR=benchmarks/zetachain_2026/llm_outputs ;;
  gptoss)   MODE=llm; strict=1; SRC=benchmarks/zetachain_2026/official/llm_outputs/gpt-oss-or-grounded/no_rag ;;
  deepseek) MODE=llm; strict=1; SRC=benchmarks/zetachain_2026/official/llm_outputs/deepseek-grounded/no_rag ;;
  *) echo "bad config"; exit 2 ;;
esac
if [ "$CFG" != random ]; then
  SEEDDIR=benchmarks/zetachain_2026/.heldout_$CFG
  rm -rf "$SEEDDIR"; mkdir -p "$SEEDDIR"
  cp "$SRC/atg.json" "$SRC/hypotheses.json" "$SEEDDIR/"
fi
PORT=$((18700 + RANDOM % 300))
python3 scripts/official/empty_rpc.py "$PORT" >/dev/null 2>&1 & RP=$!
trap 'kill $RP 2>/dev/null; [ "$CFG" != random ] && rm -rf "$REPO/benchmarks/zetachain_2026/.heldout_$CFG"' EXIT
sleep 1
export RPC MODE strict SEEDDIR OUT PORT
run_one () {  # $1 variant  $2 seed
  local VAR=$1 S=$2
  RPC_URL="http://127.0.0.1:$PORT" \
  BRIDGESENTRY_EVALUATION_MODE=official BRIDGESENTRY_OFFICIAL_VARIANT=$VAR \
  BRIDGESENTRY_OFFICIAL_SEEDS=$MODE BRIDGESENTRY_OFFICIAL_STRICT_SEEDS=$strict \
  "$BIN" --atg "$SEEDDIR/atg.json" --scenarios "$SEEDDIR/hypotheses.json" \
         --metadata benchmarks/zetachain_2026/metadata.json \
         --output "$OUT/${VAR}_s${S}.json" --budget 300 --runs 1 --seed "$S" \
         --source-rpc "http://127.0.0.1:$PORT" --dest-rpc "http://127.0.0.1:$PORT" \
         --source-block 22600000 --dest-block 22600000 > "$OUT/${VAR}_s${S}.log" 2>&1
  echo $? > "$OUT/${VAR}_s${S}.rc"
}
export -f run_one
J=$E/jobs_${CFG}.txt; : > "$J"
for V in vulnerable patched; do for S in $(seq 1042 1000 20042); do echo "$V $S" >> "$J"; done; done
echo "$CFG: $(wc -l < "$J") runs"
cat "$J" | xargs -P 6 -L1 bash -c 'run_one "$0" "$1"'
python3 - "$OUT" "$CFG" <<'PY'
import json,glob,os,sys,csv
OUT,CFG=sys.argv[1],sys.argv[2]; rows=[]
for f in sorted(glob.glob(OUT+'/*_s*.json')):
    b=os.path.basename(f)[:-5]; var=b.split('_s')[0]; seed=int(b.split('_s')[1])
    d=json.load(open(f)); c=d.get('candidates') or []
    rc=open(f[:-5]+'.rc').read().strip()
    rows.append([CFG,var,seed,rc,d.get('candidates_total'),d.get('valid_exploits'),d.get('first_valid_exploit_s'),d.get('iterations')])
rows.sort(key=lambda r:(r[1],r[2]))
with open(OUT+'/summary.csv','w',newline='') as fh:
    w=csv.writer(fh); w.writerow(['config','variant','seed','rc','candidates_total','valid_exploits','first_valid_exploit_s','iterations']); w.writerows(rows)
for var in ('vulnerable','patched'):
    rr=[r for r in rows if r[1]==var]; valid=sum(1 for r in rr if (r[5] or 0)>0); alert=sum(1 for r in rr if (r[4] or 0)>0)
    ft=[r[6] for r in rr if r[6] is not None]
    print('%s %s: valid=%d/%d alert=%d/%d rc!=0:%d%s' % (CFG,var,valid,len(rr),alert,len(rr),
          sum(1 for r in rr if r[3]!='0'), (' median_ttve=%.4f'%sorted(ft)[len(ft)//2] if ft else '')))
PY
echo "CAMPAIGN_${CFG}_DONE"
