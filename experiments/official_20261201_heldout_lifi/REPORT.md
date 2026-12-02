# Held-out incident campaign: LI.FI/Jumper GasZip facet (2024)

Frozen record. Second held-out incident under `docs/heldout_zetachain_protocol.md`;
same method as `experiments/official_20261128_heldout_zetachain`.

## Question
Does the frozen C3b grounded pipeline reconstruct an incident outside its design set? LI.FI/Jumper
(16 Jul 2024, ~US$9.7M): `GasZipFacet.depositToGasZipERC20` forwards a user-controlled swap to an
arbitrary call target/calldata with no DEX/selector allowlist, so `transferFrom(victim, attacker, amount)`
drains a token the victim approved to the aggregator. SAME mechanism class as ZetaChain (approved-token
drain), different protocol. After gpt-oss-120b's Jun-2024 cutoff; at the edge of DeepSeek-V3's mid-2024
cutoff, so for DeepSeek this is a design holdout rather than a clean temporal one.

## Setup
- Fixture `benchmarks/lifi_2024/` (self-contained vulnerable+patched, flat handler so grounded seeds
  resolve; deterministic test `lifi_2024_official_exploit_and_patch`). Reduced to the security-relevant
  swap fields (call target, calldata); patch = DEX/selector allowlist.
- Seeds: `scripts/official/generate_seeds.py --grounded --regime no_rag`, models openai/gpt-oss-120b and
  deepseek/deepseek-chat (provenance in `benchmarks/lifi_2024/official/llm_outputs/<alias>/no_rag/`).
  Actions resolved 100% (gpt-oss 19/19, DeepSeek 27/27).
- Fuzzer binary sha256 `d9cf542ecf64263565833788d9bd1c7e8936de635e9c5377580dd7011aeba848`; solc 0.8.20 sha256 `0479d44fdf9c501c25337fdc540419f1593b884a87b47f023da4f1c700fda782`; empty RPC (local fixture, not a
  mainnet fork); workstation (WSL), 6 runs in parallel. 20 seeds x 300 s x {vulnerable, patched} x
  {random, gpt-oss, DeepSeek}.

## Results (stats.txt)
```
random    vulnerable valid  0/20  alert  0/20  median_TTVE >300s (censored)
random    patched    valid  0/20  alert  0/20  median_TTVE >300s (censored)
gptoss    vulnerable valid 20/20  alert 20/20  median_TTVE 4.2 ms
gptoss    patched    valid  0/20  alert  0/20  median_TTVE >300s (censored)
deepseek  vulnerable valid 20/20  alert 20/20  median_TTVE 7.6 ms
deepseek  patched    valid  0/20  alert  0/20  median_TTVE >300s (censored)
patched-variant alert runs: 0/60
H1 per model vs random: log-rank p=9.0e-12, Fisher exact p=1.5e-11 (both <1e-10 after Holm x2)
```
random 0/20; grounded 20/20 each model; patched 0/60 alerts. Median TTVE: gpt-oss 4.2 ms, DeepSeek 7.6 ms.

## Positive control (positive_control/)
Documented exploit via `scripts/official/seed_channel_control.py`: valid exploit on the vulnerable
variant (1.7 ms), no alert on the patched variant. Run after the campaign (deviation: the protocol asks
for it before seed generation); it cannot have affected the seeds, which carry earlier generation
timestamps and receive no execution result.

## Files
`run_heldout.sh`-equivalent generic runner (`scripts/official/`), `{random,gptoss,deepseek}/`
(per-run JSON/log/rc + summary.csv), `positive_control/`, `stats.txt`.
