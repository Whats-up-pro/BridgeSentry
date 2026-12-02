#!/usr/bin/env bash
# Generic held-out campaign runner.  $1=bench  $2=cfg(random|gptoss|deepseek)  $3=block
set -u
BENCH="$1"; CFG="$2"; BLOCK="$3"
export PATH=/root/.local/solc0820:$PATH
REPO=/mnt/d/HK1_2026-2027/NT505/BridgeSentry
SC=/mnt/c/Users/Admin/AppData/Local/Temp/claude/8a86b0ff59e97214/da9d8331-f2fe-435a-9476-d57469ed07c9/scratchpad
export REPO BIN=$SC/hpcbin/bridgesentry-fuzzer
cd "$REPO" || exit 2
case "$BENCH" in
  lifi_2024)        E=$REPO/experiments/official_20261201_heldout_lifi ;;
  hyperbridge_2026) E=$REPO/experiments/official_20261201_heldout_hyperbridge ;;
  *) echo "unknown bench $BENCH"; exit 2 ;;
esac
OUT=$E/$CFG; mkdir -p "$OUT"
case "$CFG" in
  random)   MODE=random; strict=0; SEEDDIR=benchmarks/$BENCH/llm_outputs ;;
  gptoss)   MODE=llm; strict=1; SRC=benchmarks/$BENCH/official/llm_outputs/gpt-oss-or-grounded/no_rag ;;
  deepseek) MODE=llm; strict=1; SRC=benchmarks/$BENCH/official/llm_outputs/deepseek-grounded/no_rag ;;
  *) echo "bad config"; exit 2 ;;
esac
if [ "$CFG" != random ]; then
  SEEDDIR=benchmarks/$BENCH/.heldout_$CFG
  rm -rf "$SEEDDIR"; mkdir -p "$SEEDDIR"
  cp "$SRC/atg.json" "$SRC/hypotheses.json" "$SEEDDIR/"
fi
PORT=$(( ${PORT_BASE:-19200} + RANDOM % 180 ))
python3 scripts/official/empty_rpc.py "$PORT" >/dev/null 2>&1 & RP=$!
trap 'kill $RP 2>/dev/null; [ "$CFG" != random ] && rm -rf "$REPO/$SEEDDIR"' EXIT
sleep 1
run_one () {
  local VAR=$1 S=$2
  RPC_URL="http://127.0.0.1:$PORT" \
  BRIDGESENTRY_EVALUATION_MODE=official BRIDGESENTRY_OFFICIAL_VARIANT=$VAR \
  BRIDGESENTRY_OFFICIAL_SEEDS=$MODE BRIDGESENTRY_OFFICIAL_STRICT_SEEDS=$strict \
  "$BIN" --atg "$SEEDDIR/atg.json" --scenarios "$SEEDDIR/hypotheses.json" \
         --metadata benchmarks/$BENCH/metadata.json \
         --output "$OUT/${VAR}_s${S}.json" --budget 300 --runs 1 --seed "$S" \
         --source-rpc "http://127.0.0.1:$PORT" --dest-rpc "http://127.0.0.1:$PORT" \
         --source-block "$BLOCK" --dest-block "$BLOCK" > "$OUT/${VAR}_s${S}.log" 2>&1
  echo $? > "$OUT/${VAR}_s${S}.rc"
}
export -f run_one
export BIN PORT MODE strict SEEDDIR OUT BENCH REPO BLOCK
J=$E/jobs_${CFG}.txt; : > "$J"
for V in vulnerable patched; do for S in $(seq 1042 1000 20042); do echo "$V $S" >> "$J"; done; done
echo "$BENCH/$CFG: $(wc -l < "$J") runs"
cat "$J" | xargs -P 6 -L1 bash -c 'run_one "$0" "$1"'
python3 - "$OUT" "$CFG" <<'PY'
import json,glob,os,sys,csv
OUT,CFG=sys.argv[1],sys.argv[2]; rows=[]
for f in sorted(glob.glob(OUT+'/*_s*.json')):
    b=os.path.basename(f)[:-5]; var=b.split('_s')[0]; seed=int(b.split('_s')[1])
    d=json.load(open(f)); rc=open(f[:-5]+'.rc').read().strip()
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
echo "CAMPAIGN_${BENCH}_${CFG}_DONE"
