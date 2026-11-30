# Held-out incident campaign: ZetaChain GatewayEVM (2026)

Frozen record. Protocol: `docs/heldout_zetachain_protocol.md`, committed in `1818dc1`
(2026-11-28) before any seed set for this incident was generated. Results are reported
whatever they show; deviations from the protocol are listed below.

## Question

C3b's grounded seed generation was designed after the ungrounded campaign on the same
five incidents, so those five cannot show whether the design was fitted to them. This
campaign runs the frozen C3b pipeline on one incident that was not among the five and
postdates the stated training cutoff of both generating models (H1: grounded
no-retrieval seeds reach a valid exploit in more runs, or sooner, than random seeds).

## Setup and provenance

| Item | Value |
| --- | --- |
| Incident | ZetaChain GatewayEVM arbitrary-call drain, 2026-04-26 (held out from C3b design; after the 06/2024 cutoff of gpt-oss-120b and the mid-2024 cutoff of DeepSeek-V3) |
| Fixture | `benchmarks/zetachain_2026/` (vulnerable + patched re-implementation, `official/spec.json`, deterministic test `zetachain_2026_official_exploit_and_patch`), added in `1818dc1`, made self-contained in `f02b4ea` before seed generation |
| Seed generation | `scripts/official/generate_seeds.py --grounded`, regime `no_rag`, temperature 0.3, git `f02b4ea`; seed-generation code (Module 1, Module 2, prompts, seed compiler, `generate_seeds.py`) identical to the C3b freeze `093e5ae` (`git diff 093e5ae f02b4ea` empty on those paths) |
| Models | `openai/gpt-oss-120b` (generated 2026-11-29T12:20Z) and `deepseek/deepseek-chat` (DeepSeek-V3, 12:25Z), both through the OpenRouter endpoint; full provenance in `benchmarks/zetachain_2026/official/llm_outputs/<alias>/no_rag/provenance.json` |
| Fuzzer binary | cluster build, sha256 `d9cf542ecf64263565833788d9bd1c7e8936de635e9c5377580dd7011aeba848` (same binary as C3b, DeepSeek and A5) |
| solc | 0.8.20, sha256 `0479d44fdf9c501c25337fdc540419f1593b884a87b47f023da4f1c700fda782` |
| Chain state | empty RPC (`scripts/official/empty_rpc.py`): local fixture execution, **not** a mainnet fork |
| Runs | 3 configurations x {vulnerable, patched} x 20 seeds (1042..20042) x 300 s; strict LLM seeds for the grounded configurations; random seeds use the fixture's placeholder `llm_outputs/atg.json` (real contracts and functions, no LLM scenario) |
| Hardware | developer workstation (WSL), 6 runs in parallel (`run_heldout.sh`); times are relative, not comparable to HPC campaigns |

## Results (`stats.txt`, reproduced by `python3 heldout_analysis.py`)

| Configuration | Vulnerable: valid | 95% CI | Median TTVE | Patched: alerts |
| --- | --- | --- | --- | --- |
| Random seeds | 0 / 20 | [0.000, 0.168] | > 300 s (all censored) | 0 / 20 |
| Grounded gpt-oss-120b, no retrieval | 20 / 20 | [0.832, 1.000] | 0.0013 s | 0 / 20 |
| Grounded DeepSeek-V3, no retrieval | 20 / 20 | [0.832, 1.000] | 0.0140 s | 0 / 20 |

- H1, each model against random seeds: log-rank chi2 = 46.54, p = 9.0e-12 (primary);
  Fisher exact p = 1.45e-11 (secondary); both below 1e-10 after Holm adjustment over
  the two models. **H1 supported for both models.**
- Patched-variant alert runs: 0 / 60. Every run exited with rc = 0.

## Seed-channel diagnostics and cost

| Seed set | Scenarios | Actions resolved by harness | Invariant prompts compiled (first round / 1 repair / 2 repairs) | Tokens (in / out, calls) | Est. cost | Latency M1 + M2 |
| --- | --- | --- | --- | --- | --- | --- |
| gpt-oss-120b | 16 | 21 / 21 | 16 / 16 (9 / 6 / 1) | 44,259 / 54,065, 26 | US$0.016 | 43.7 s + 257.5 s |
| DeepSeek-V3 | 15 | 18 / 18 | 15 / 15 (13 / 2 / 0) | 31,422 / 5,358, 19 | US$0.014 | 32.0 s + 88.6 s |

Cost is an estimate at the OpenRouter list prices recorded in
`experiments/official_20261128_a8_cost_latency/REPORT.md` (gpt-oss-120b $0.05/M in,
$0.25/M out; deepseek-chat $0.2574/M in, $1.0287/M out), not a billed amount. Unlike
C3b, one gpt-oss-120b invariant prompt needed the second repair round.

## Positive control (`positive_control/`)

The documented exploit, transcribed from the deterministic Rust test into
`tests/data/seed_channel_positive_control.json` and compiled by
`scripts/official/seed_channel_control.py`, yields a valid exploit on the vulnerable
variant (first valid exploit at 0.0018 s, 2 of 2 candidates valid) and no alert on the
patched variant (seed 1042, 30 s budget, same binary). `tests/test_seed_compiler.py`:
28 passed, 1 skipped.

## Deviations from the protocol

1. **Positive control run after the campaign.** The protocol requires the seed-channel
   positive control to pass before any seed is generated. It was run on
   2026-11-30T13:53Z (`positive_control/RUN_AT.txt`), after seed generation and
   fuzzing. It passed. It cannot have influenced the seeds: generation receives no
   execution result, and the seed sets carry generation timestamps of 2026-11-29. The
   fixture's deterministic test (documented exploit passes the seven evidence gates;
   the patched variant rejects it) was committed with the fixture in `1818dc1`, before
   seed generation.
2. **Random-campaign summary regenerated.** The runner's wrapper for the random
   configuration exited with code 2 after the runs finished, without writing
   `random/summary.csv`. All 40 random runs have rc = 0 and a result JSON; the summary
   was regenerated afterwards from those JSON files with the runner's own aggregation
   logic. No run was repeated.
3. **Patched-run count.** The protocol text says "alert runs / 80"; the design it
   describes (2 grounded x 20 + 1 random x 20 patched runs) has 60 patched runs, which
   is what was run.
4. **Machine.** Runs were executed on the developer workstation (WSL) rather than on the
   HPC cluster, with the same fuzzer binary.

## Limits

One held-out incident is a limited test of transfer. The fixture is a short
re-implementation, as are the other incidents, which favors a model that reads the
whole contract. Both models share a training cutoff of about mid-2024.

## Files

`run_heldout.sh` (runner as executed; config argument `random|gptoss|deepseek`),
`jobs_*.txt`, `{random,gptoss,deepseek}/` (per-run JSON, log, rc, `summary.csv`),
`positive_control/`, `heldout_analysis.py`, `stats.txt`.
