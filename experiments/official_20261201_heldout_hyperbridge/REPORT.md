# Held-out incident campaign: Hyperbridge ISMP TokenGateway (2026)

Frozen record. Third held-out incident under `docs/heldout_zetachain_protocol.md`; a DIFFERENT mechanism
class from ZetaChain/LiFi (forged-proof mint rather than approved-token drain).

## Question
Does the frozen C3b grounded pipeline reconstruct a different-mechanism incident outside its design set?
Hyperbridge (13 Apr 2026, ~US$237K extracted, ~1.2B unbacked tokens minted): a missing
`leaf.index < leafCount` bounds check lets the MMR proof verifier fail open on an out-of-range leaf and
return `proof[0]`; the attacker sets `proof[0]` = the committed overlay root, so a forged ChangeAssetAdmin
message verifies, grants the attacker the bridged-token minter role, and mints unbacked supply. After both
models' mid-2024 cutoff. Source: Verichains.

## Setup
- Fixture `benchmarks/hyperbridge_2026/` (self-contained vulnerable+patched; flat handler
  leafIndex/leafCount/proof0/message so grounded seeds resolve; deterministic test
  `hyperbridge_2026_official_exploit_and_patch`). Patch = the one-line `require(leafIndex < leafCount)`.
- Seeds: no_rag grounded, openai/gpt-oss-120b and deepseek/deepseek-chat (provenance in
  `benchmarks/hyperbridge_2026/official/llm_outputs/<alias>/no_rag/`).
- Fuzzer binary sha256 `d9cf542ecf64263565833788d9bd1c7e8936de635e9c5377580dd7011aeba848`; solc 0.8.20; empty RPC; workstation (WSL). 20 seeds x 300 s x
  {vulnerable, patched} x {random, gpt-oss, DeepSeek}.

## Results (stats.txt)
```
random    vulnerable valid  0/20  alert  0/20  median_TTVE >300s (censored)
random    patched    valid  0/20  alert  0/20  median_TTVE >300s (censored)
gptoss    vulnerable valid 20/20  alert 20/20  median_TTVE 1.0 ms
gptoss    patched    valid  0/20  alert  0/20  median_TTVE >300s (censored)
deepseek  vulnerable valid 20/20  alert 20/20  median_TTVE 29.0 ms
deepseek  patched    valid  0/20  alert  0/20  median_TTVE >300s (censored)
patched-variant alert runs: 0/60
H1 per model vs random: log-rank p=9.0e-12, Fisher exact p=1.5e-11 (both <1e-10 after Holm x2)
```
random 0/20; grounded 20/20 each model; patched 0/60 alerts. Median TTVE: gpt-oss 1.0 ms, DeepSeek 29 ms.

## Fixture correction (disclosed)
An earlier version of the MMR model returned `proof[0]` for EVERY non-single-leaf case, so the patched
variant was bypassable with an in-range `(leafIndex=0, leafCount=2)` input and the fuzzer's
patched-variant control correctly flagged it (patched alert 20/20, `patched_rejected` gate failing). The
model was corrected so the fail-open path fires only for an out-of-range index (`leaf.index >= leafCount`,
the documented bug) while an in-range leaf binds the root to the leaf hash; the one-line patch then
genuinely blocks the forgery. The results above are from the corrected fixture (patched 0/60). This is the
execution-only oracle and its patched-variant control doing their job during fixture development.

## Positive control (positive_control/)
Documented exploit via the seed compiler: valid exploit on the vulnerable variant (16.5 ms), no alert on
the patched variant. Run after the campaign (same deviation and reasoning as the other held-out
incidents).

## Files
generic runner (`scripts/official/`), `{random,gptoss,deepseek}/` (per-run JSON/log/rc + summary.csv),
`positive_control/`, `stats.txt`, `_deploylog/`.
