//! Option-A official evaluation path (execution-only).
//!
//! Nothing in this module reads scenario text as an oracle fact. LLM scenarios
//! are used only as *seeds* (which contract/function to call and with which
//! argument values); every reported finding is derived from committed EVM
//! execution: ERC-20 `Transfer` logs, relay deliveries that were actually
//! executed on the destination EVM, and coverage observed by the inspector.
//!
//! A fixture opts in by providing `<benchmark>/official/spec.json`, which
//! declares how to deploy the vulnerable / patched / benign variants, the
//! pre-incident setup (admin calls, honest deposits), the faithful relay rules
//! (source event -> destination call executed by the relayer), paired assets,
//! and the protocol release entrypoints that define the target root-cause path.
//!
//! Oracle (execution-derived asset conservation): the attacker-controlled
//! address set must not end a trace with a net positive balance in any
//! (paired) asset. Attacker-controlled = every address that is not a deployed
//! contract, the deployer, the relayer, a declared victim, or the zero address.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::Instant;

use ethers_core::abi::{Abi, Function, ParamType, RawLog, StateMutability, Token};
use ethers_core::types::{H160, H256, U256 as EU256};
use eyre::{eyre, Result};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use revm::primitives::{keccak256, Address, U256};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::RuntimeContext;
use crate::coverage_tracker::CoverageTracker;
use crate::dual_evm::{default_caller, DualEvm, DualEvmSnapshot, TxOutcome};
use crate::evidence::{ExploitEvidenceGates, ObservationStatus};
use crate::official_validator::{finalize_exploit_evidence, SupplementalExploitEvidence};

// ---------------------------------------------------------------------------
// Spec
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct OfficialSpec {
    pub fixture_id: String,
    /// variant name -> contracts directory relative to the benchmark dir.
    pub variants: HashMap<String, String>,
    #[serde(default)]
    pub cross_chain: bool,
    pub deploy: Vec<DeployStep>,
    #[serde(default)]
    pub setup: Vec<CallStep>,
    #[serde(default)]
    pub relay: Vec<RelayRule>,
    #[serde(default)]
    pub victims: Vec<String>,
    /// Groups of `"Name"` token contracts that represent the same asset
    /// (e.g. canonical token on source + wrapped token on destination).
    #[serde(default)]
    pub asset_pairs: Vec<Vec<String>>,
    /// `"Contract.function"` entries that constitute the documented
    /// root-cause path (release/mint/unlock entrypoints).
    #[serde(default)]
    pub release_entrypoints: Vec<String>,
    /// Off-chain capability required by the incident (e.g. key compromise).
    /// Recorded for reporting; the official harness never grants it.
    #[serde(default)]
    pub required_offchain_capability: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    /// On-chain fork mode: real deployed contracts/tokens, recorded
    /// exploit calldata as seeds, and a minimal patch control. When set,
    /// World::build forks the real bytecode instead of compile+deploy.
    #[serde(default)]
    pub onchain: Option<OnchainSpec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OnchainSpec {
    /// Real contracts/tokens, each at its deployed address on the fork.
    pub contracts: Vec<OnchainContract>,
    /// Recorded real exploit transactions, replayed as initial seeds.
    #[serde(default)]
    pub seeds: Vec<OnchainSeed>,
    /// Minimal patch control applied only to the `patched` variant.
    #[serde(default)]
    pub patch: PatchSpec,
    /// Extra addresses to fund with gas ETH (attacker/relayer always funded).
    #[serde(default)]
    pub fund: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OnchainContract {
    pub name: String,
    pub side: String,
    pub address: String,
    /// Human-readable signatures (e.g. `process(bytes)`); used to synthesize a
    /// minimal ABI when `abi` is absent.
    #[serde(default)]
    pub signatures: Vec<String>,
    /// Inline JSON ABI (preferred when events must be parsed for relay).
    #[serde(default)]
    pub abi: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OnchainSeed {
    pub contract: String,
    pub calldata: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PatchSpec {
    #[serde(default)]
    pub storage: Vec<StorageOverride>,
    #[serde(default)]
    pub code: Vec<CodeOverride>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StorageOverride {
    pub side: String,
    pub address: String,
    pub slot: String,
    pub value: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CodeOverride {
    pub side: String,
    pub address: String,
    pub runtime: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeployStep {
    pub name: String,
    pub contract: String,
    pub side: String,
    #[serde(default)]
    pub args: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CallStep {
    #[serde(default = "default_from")]
    pub from: String,
    pub to: String,
    #[serde(rename = "fn")]
    pub function: String,
    #[serde(default)]
    pub args: Vec<Value>,
}

fn default_from() -> String {
    "deployer".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct RelayRule {
    pub emitter: String,
    pub event: String,
    pub to: String,
    #[serde(rename = "fn")]
    pub function: String,
    /// Values: `"ev:<param name>"`, a `"$Name"` contract reference, a role
    /// (`"relayer"`, `"deployer"`) or a literal.
    pub args: Vec<Value>,
}

// ---------------------------------------------------------------------------
// World (one deployed variant on a fresh dual EVM)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    Source,
    Dest,
}

impl Side {
    fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "source" | "src" => Ok(Side::Source),
            "dest" | "destination" | "dst" => Ok(Side::Dest),
            other => Err(eyre!("unknown side `{other}`")),
        }
    }
    fn as_str(&self) -> &'static str {
        match self {
            Side::Source => "source",
            Side::Dest => "dest",
        }
    }
}

#[derive(Clone)]
struct Deployed {
    name: String,
    contract: String,
    side: Side,
    addr: Address,
    abi: Abi,
}

struct World {
    dual: DualEvm,
    contracts: Vec<Deployed>,
    base: Option<DualEvmSnapshot>,
    excluded: HashSet<Address>,
    asset_of: HashMap<(Side, Address), String>,
    deploy_log: Vec<String>,
}

fn addr_from_hex(s: &str) -> Option<Address> {
    Address::from_str(s.trim()).ok()
}

pub fn deployer() -> Address {
    addr_from_hex("0x000000000000000000000000000000000000dEaD").unwrap()
}
pub fn relayer() -> Address {
    addr_from_hex("0x00000000000000000000000000000000000Be1a7").unwrap()
}
pub fn attacker() -> Address {
    default_caller()
}

fn to_h160(a: Address) -> H160 {
    H160::from_slice(a.as_slice())
}
fn from_h160(a: H160) -> Address {
    Address::from_slice(a.as_bytes())
}

/// Compile every `.sol` under `dir` with the `solc` on PATH.
fn compile_dir(dir: &Path, extra_allow: &[PathBuf]) -> Result<HashMap<String, (Abi, Vec<u8>)>> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().map(|x| x == "sol").unwrap_or(false) {
                files.push(p);
            }
        }
    }
    if files.is_empty() {
        return Err(eyre!("no .sol files under {}", dir.display()));
    }
    files.sort();
    let mut allow: Vec<String> = vec![dir.to_string_lossy().to_string()];
    allow.extend(extra_allow.iter().map(|p| p.to_string_lossy().to_string()));
    let out = Command::new("solc")
        .arg("--evm-version")
        .arg("london")
        .arg("--combined-json")
        .arg("abi,bin")
        .arg("--allow-paths")
        .arg(allow.join(","))
        .args(&files)
        .output()
        .map_err(|e| eyre!("failed to run solc: {e}"))?;
    if !out.status.success() {
        return Err(eyre!("solc failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let v: Value = serde_json::from_slice(&out.stdout)?;
    let mut res = HashMap::new();
    for (k, blob) in v["contracts"].as_object().ok_or_else(|| eyre!("solc: no contracts"))? {
        let short = k.rsplit(':').next().unwrap_or(k).to_string();
        let bin = blob["bin"].as_str().unwrap_or("");
        if bin.is_empty() {
            continue;
        }
        let abi_val = match &blob["abi"] {
            Value::String(s) => serde_json::from_str::<Value>(s)?,
            other => other.clone(),
        };
        let abi: Abi = serde_json::from_value(abi_val)?;
        res.insert(short, (abi, hex::decode(bin)?));
    }
    Ok(res)
}

impl World {
    fn build(ctx: &RuntimeContext, spec: &OfficialSpec, bench_dir: &Path, variant: &str) -> Result<Self> {
        if spec.onchain.is_some() {
            return Self::build_onchain(ctx, spec, variant);
        }
        let rel = spec
            .variants
            .get(variant)
            .ok_or_else(|| eyre!("spec has no `{variant}` variant"))?;
        let dir = bench_dir.join(rel);
        let shared = bench_dir.join("..").join("_shared");
        let common = bench_dir.join("..").join("_official_common");
        let compiled = compile_dir(&dir, &[shared, common])?;

        let mut dual = crate::fuzz_loop::init_dual_evm(ctx)
            .ok_or_else(|| eyre!("official mode requires a dual-EVM (set --source-rpc/--dest-rpc/--*-block)"))?;
        dual.reset_benchmark_deployer();
        let big = U256::from(10u8).pow(U256::from(30u8));
        let mut funded = vec![attacker(), relayer(), deployer()];
        let victims: Vec<Address> = spec.victims.iter().filter_map(|s| addr_from_hex(s)).collect();
        funded.extend(victims.iter().copied());
        for a in &funded {
            dual.fund_source(*a, big);
            dual.fund_dest(*a, big);
        }

        let mut w = World {
            dual,
            contracts: Vec::new(),
            base: None,
            excluded: HashSet::new(),
            asset_of: HashMap::new(),
            deploy_log: Vec::new(),
        };

        for step in &spec.deploy {
            let side = Side::parse(&step.side)?;
            let (abi, bin) = compiled
                .get(&step.contract)
                .ok_or_else(|| eyre!("contract `{}` not compiled from {}", step.contract, dir.display()))?
                .clone();
            let mut init = bin.clone();
            if let Some(ctor) = abi.constructor() {
                let kinds: Vec<ParamType> = ctor.inputs.iter().map(|p| p.kind.clone()).collect();
                let toks = w.resolve_args(&kinds, &step.args, None)?;
                init = ctor
                    .encode_input(bin, &toks)
                    .map_err(|e| eyre!("ctor encode {}: {e}", step.name))?;
            }
            let addr = match side {
                Side::Source => w.dual.deploy_mock_on_source(&init),
                Side::Dest => w.dual.deploy_mock_on_dest(&init),
            }
            .map_err(|e| eyre!("deploy {}: {e}", step.name))?;
            w.deploy_log.push(format!("{}={}@{} ({})", step.name, addr, side.as_str(), step.contract));
            w.contracts.push(Deployed {
                name: step.name.clone(),
                contract: step.contract.clone(),
                side,
                addr,
                abi,
            });
        }

        for c in &w.contracts {
            w.excluded.insert(c.addr);
        }
        w.excluded.insert(deployer());
        w.excluded.insert(relayer());
        w.excluded.insert(Address::ZERO);
        for v in &victims {
            w.excluded.insert(*v);
        }
        for (gi, group) in spec.asset_pairs.iter().enumerate() {
            let label = format!("asset{gi}:{}", group.join("+"));
            for name in group {
                if let Some(c) = w.contract(name) {
                    w.asset_of.insert((c.side, c.addr), label.clone());
                }
            }
        }

        // Pre-incident setup is executed by the declared actor and relayed
        // faithfully, exactly like attack traffic.
        let mut cov = CoverageTracker::default();
        for st in &spec.setup {
            let from = w.role_address(&st.from)?;
            let idx = w
                .contract_index(&st.to)
                .ok_or_else(|| eyre!("setup: unknown contract `{}`", st.to))?;
            let (func, toks) = w.function_call(idx, &st.function, &st.args, None)?;
            let rec = w.execute_call(spec, idx, &func, &toks, from, &mut cov, Kind::Setup)?;
            if rec.iter().any(|r| !r.success) {
                return Err(eyre!(
                    "setup call {}.{} reverted: {}",
                    st.to,
                    st.function,
                    rec.iter().map(|r| r.status.clone()).collect::<Vec<_>>().join(" | ")
                ));
            }
        }
        w.base = Some(w.dual.capture_snapshot());
        Ok(w)
    }

    /// On-chain fork build: contracts live at their real deployed addresses on
    /// the forked chain(s); no compilation or mock deployment. The attacker is
    /// funded with gas ETH only (never bridge assets). The `patched` variant
    /// applies the declared minimal patch (storage/code override) over the same
    /// forked state so the paired control shares identical addresses.
    fn build_onchain(ctx: &RuntimeContext, spec: &OfficialSpec, variant: &str) -> Result<Self> {
        let oc = spec
            .onchain
            .as_ref()
            .ok_or_else(|| eyre!("build_onchain called without an `onchain` spec"))?;
        let mut dual = crate::fuzz_loop::init_dual_evm(ctx).ok_or_else(|| {
            eyre!("onchain mode requires a dual-EVM fork (set --source-rpc/--dest-rpc/--*-block)")
        })?;
        dual.reset_benchmark_deployer();
        let big = U256::from(10u8).pow(U256::from(30u8));
        let mut funded = vec![attacker(), relayer()];
        funded.extend(oc.fund.iter().filter_map(|s| addr_from_hex(s)));
        let victims: Vec<Address> = spec.victims.iter().filter_map(|s| addr_from_hex(s)).collect();
        funded.extend(victims.iter().copied());
        for a in &funded {
            dual.fund_source(*a, big);
            dual.fund_dest(*a, big);
        }

        let mut w = World {
            dual,
            contracts: Vec::new(),
            base: None,
            excluded: HashSet::new(),
            asset_of: HashMap::new(),
            deploy_log: Vec::new(),
        };

        for c in &oc.contracts {
            let side = Side::parse(&c.side)?;
            let addr = addr_from_hex(&c.address)
                .ok_or_else(|| eyre!("onchain contract `{}`: bad address {}", c.name, c.address))?;
            let abi: Abi = match &c.abi {
                Some(j) => serde_json::from_value(j.clone())
                    .map_err(|e| eyre!("onchain `{}` inline abi: {e}", c.name))?,
                None => abi_from_signatures(&c.signatures)
                    .map_err(|e| eyre!("onchain `{}`: {e}", c.name))?,
            };
            w.deploy_log.push(format!("{}={}@{} (onchain real)", c.name, addr, side.as_str()));
            w.contracts.push(Deployed {
                name: c.name.clone(),
                contract: c.name.clone(),
                side,
                addr,
                abi,
            });
        }

        for c in &w.contracts {
            w.excluded.insert(c.addr);
        }
        w.excluded.insert(deployer());
        w.excluded.insert(relayer());
        w.excluded.insert(Address::ZERO);
        for v in &victims {
            w.excluded.insert(*v);
        }
        for (gi, group) in spec.asset_pairs.iter().enumerate() {
            let label = format!("asset{gi}:{}", group.join("+"));
            for name in group {
                if let Some(c) = w.contract(name) {
                    w.asset_of.insert((c.side, c.addr), label.clone());
                }
            }
        }

        if variant == "patched" {
            for sov in &oc.patch.storage {
                let side = Side::parse(&sov.side)?;
                let addr = addr_from_hex(&sov.address)
                    .ok_or_else(|| eyre!("patch storage: bad address {}", sov.address))?;
                let slot = u256_from_hex(&sov.slot)
                    .ok_or_else(|| eyre!("patch storage: bad slot {}", sov.slot))?;
                let value = u256_from_hex(&sov.value)
                    .ok_or_else(|| eyre!("patch storage: bad value {}", sov.value))?;
                match side {
                    Side::Source => w.dual.set_storage_source(addr, slot, value),
                    Side::Dest => w.dual.set_storage_dest(addr, slot, value),
                }
                .map_err(|e| eyre!("patch storage {}: {e}", sov.address))?;
                w.deploy_log.push(format!("patch storage {}[{}]={} @{}", addr, sov.slot, sov.value, side.as_str()));
            }
            for cov in &oc.patch.code {
                let side = Side::parse(&cov.side)?;
                let addr = addr_from_hex(&cov.address)
                    .ok_or_else(|| eyre!("patch code: bad address {}", cov.address))?;
                let code = hex::decode(cov.runtime.trim_start_matches("0x"))
                    .map_err(|e| eyre!("patch code hex: {e}"))?;
                match side {
                    Side::Source => w.dual.set_code_source(addr, code),
                    Side::Dest => w.dual.set_code_dest(addr, code),
                }
                .map_err(|e| eyre!("patch code {}: {e}", cov.address))?;
                w.deploy_log.push(format!("patch code {} ({}B) @{}", addr, cov.runtime.len() / 2, side.as_str()));
            }
        }

        let mut cov = CoverageTracker::default();
        for st in &spec.setup {
            let from = w.role_address(&st.from)?;
            let idx = w
                .contract_index(&st.to)
                .ok_or_else(|| eyre!("setup: unknown contract `{}`", st.to))?;
            let (func, toks) = w.function_call(idx, &st.function, &st.args, None)?;
            let rec = w.execute_call(spec, idx, &func, &toks, from, &mut cov, Kind::Setup)?;
            if rec.iter().any(|r| !r.success) {
                return Err(eyre!(
                    "setup call {}.{} reverted: {}",
                    st.to,
                    st.function,
                    rec.iter().map(|r| r.status.clone()).collect::<Vec<_>>().join(" | ")
                ));
            }
        }
        w.base = Some(w.dual.capture_snapshot());
        Ok(w)
    }

    fn contract(&self, name: &str) -> Option<&Deployed> {
        let n = name.trim_start_matches('$');
        self.contracts.iter().find(|c| c.name == n)
    }
    fn contract_index(&self, name: &str) -> Option<usize> {
        let n = name.trim_start_matches('$');
        self.contracts.iter().position(|c| c.name == n)
    }

    fn role_address(&self, role: &str) -> Result<Address> {
        match role {
            "deployer" => Ok(deployer()),
            "relayer" => Ok(relayer()),
            "attacker" => Ok(attacker()),
            s if s.starts_with('$') => self
                .contract(s)
                .map(|c| c.addr)
                .ok_or_else(|| eyre!("unknown contract ref {s}")),
            s => addr_from_hex(s).ok_or_else(|| eyre!("bad actor `{s}`")),
        }
    }

    fn is_attacker(&self, a: Address) -> bool {
        !self.excluded.contains(&a)
    }

    fn function_call(
        &self,
        idx: usize,
        name: &str,
        args: &[Value],
        ev: Option<&HashMap<String, Token>>,
    ) -> Result<(Function, Vec<Token>)> {
        let c = &self.contracts[idx];
        let funcs = c
            .abi
            .functions_by_name(name)
            .map_err(|_| eyre!("{} has no function {name}", c.name))?;
        let f = funcs
            .iter()
            .find(|f| f.inputs.len() == args.len())
            .or_else(|| funcs.first())
            .ok_or_else(|| eyre!("{} has no function {name}", c.name))?
            .clone();
        let kinds: Vec<ParamType> = f.inputs.iter().map(|p| p.kind.clone()).collect();
        let toks = self.resolve_args(&kinds, args, ev)?;
        Ok((f, toks))
    }

    fn resolve_args(&self, kinds: &[ParamType], args: &[Value], ev: Option<&HashMap<String, Token>>) -> Result<Vec<Token>> {
        if kinds.len() != args.len() {
            return Err(eyre!("arity mismatch: expected {}, got {}", kinds.len(), args.len()));
        }
        kinds
            .iter()
            .zip(args)
            .map(|(k, v)| self.resolve_value(k, v, ev))
            .collect()
    }

    fn resolve_value(&self, kind: &ParamType, v: &Value, ev: Option<&HashMap<String, Token>>) -> Result<Token> {
        if let Value::String(s) = v {
            if let Some(name) = s.strip_prefix("ev:") {
                return ev
                    .and_then(|m| m.get(name).cloned())
                    .ok_or_else(|| eyre!("relay: event has no field `{name}`"));
            }
            if s.starts_with('$') || matches!(s.as_str(), "deployer" | "relayer" | "attacker") {
                if matches!(kind, ParamType::Address) {
                    return Ok(Token::Address(to_h160(self.role_address(s)?)));
                }
            }
        }
        if let (ParamType::Tuple(parts), Value::Array(items)) = (kind, v) {
            let toks = parts
                .iter()
                .zip(items)
                .map(|(k, x)| self.resolve_value(k, x, ev))
                .collect::<Result<Vec<_>>>()?;
            return Ok(Token::Tuple(toks));
        }
        literal_token(kind, v).ok_or_else(|| eyre!("cannot encode {v} as {kind:?}"))
    }

    /// Execute one top-level call plus any faithful relay deliveries it
    /// triggers. Returns one record per executed transaction.
    fn execute_call(
        &mut self,
        spec: &OfficialSpec,
        idx: usize,
        func: &Function,
        toks: &[Token],
        from: Address,
        cov: &mut CoverageTracker,
        kind: Kind,
    ) -> Result<Vec<TxRecord>> {
        let data = func.encode_input(toks).map_err(|e| eyre!("encode {}: {e}", func.name))?;
        let c = self.contracts[idx].clone();
        let mut out = vec![self.raw_exec(c.side, from, c.addr, &data, cov, kind, &c.name, &func.name)];
        if c.side == Side::Source && out[0].success {
            let logs = out[0].logs.clone();
            for log in logs {
                for rule in &spec.relay {
                    let Some(em) = self.contract(&rule.emitter) else { continue };
                    if em.addr != log.address || em.side != Side::Source {
                        continue;
                    }
                    let Ok(event) = em.abi.event(&rule.event) else { continue };
                    if log.topics().first().map(|t| t.0) != Some(event.signature().0) {
                        continue;
                    }
                    let raw = RawLog {
                        topics: log.topics().iter().map(|t| H256::from_slice(t.as_slice())).collect(),
                        data: log.data.data.to_vec(),
                    };
                    let Ok(parsed) = event.parse_log(raw) else { continue };
                    let fields: HashMap<String, Token> =
                        parsed.params.into_iter().map(|p| (p.name, p.value)).collect();
                    let Some(didx) = self.contract_index(&rule.to) else { continue };
                    let Ok((dfunc, dtoks)) = self.function_call(didx, &rule.function, &rule.args, Some(&fields)) else {
                        continue;
                    };
                    let Ok(ddata) = dfunc.encode_input(&dtoks) else { continue };
                    let d = self.contracts[didx].clone();
                    let rk = if kind == Kind::Setup { Kind::Setup } else { Kind::Relay };
                    out.push(self.raw_exec(d.side, relayer(), d.addr, &ddata, cov, rk, &d.name, &dfunc.name));
                }
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn raw_exec(
        &mut self,
        side: Side,
        from: Address,
        to: Address,
        data: &[u8],
        cov: &mut CoverageTracker,
        kind: Kind,
        cname: &str,
        fname: &str,
    ) -> TxRecord {
        let payload = crate::fuzz_loop::build_payload(from, to, data);
        let mut iter_cov = CoverageTracker::default();
        let res: Result<TxOutcome, String> = match side {
            Side::Source => self.dual.execute_on_source_with_inspector_full(&payload, &mut iter_cov),
            Side::Dest => self.dual.execute_on_dest_with_inspector_full(&payload, &mut iter_cov),
        };
        let fixture_pcs = iter_cov
            .touched
            .iter()
            .filter(|(a, _)| self.excluded.contains(a) && *a != Address::ZERO)
            .count();
        cov.merge(&iter_cov);
        match res {
            Ok(o) => TxRecord {
                side,
                kind,
                entry: format!("{cname}.{fname}"),
                success: o.success,
                status: o.status.clone(),
                logs: if o.success { o.logs } else { vec![] },
                fixture_pcs,
            },
            Err(e) => TxRecord {
                side,
                kind,
                entry: format!("{cname}.{fname}"),
                success: false,
                status: e,
                logs: vec![],
                fixture_pcs,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Setup,
    Attack,
    Relay,
}

#[derive(Clone)]
struct TxRecord {
    side: Side,
    kind: Kind,
    entry: String,
    success: bool,
    status: String,
    logs: Vec<revm::primitives::Log>,
    fixture_pcs: usize,
}

// ---------------------------------------------------------------------------
// Literal encoding (spec values and LLM scenario parameters)
// ---------------------------------------------------------------------------

fn parse_uint(s: &str) -> Option<EU256> {
    let t = s.trim().replace('_', "").replace(',', "");
    if let Some(h) = t.strip_prefix("0x") {
        return EU256::from_str_radix(h, 16).ok();
    }
    if let Some((m, e)) = t.split_once(['e', 'E']) {
        let exp: u32 = e.parse().ok()?;
        let (int, frac) = m.split_once('.').unwrap_or((m, ""));
        if frac.len() as u32 > exp {
            return None;
        }
        let digits = format!("{int}{frac}");
        let base = EU256::from_dec_str(&digits).ok()?;
        return base.checked_mul(EU256::from(10u8).pow(EU256::from(exp - frac.len() as u32)));
    }
    EU256::from_dec_str(&t).ok()
}

fn literal_token(kind: &ParamType, v: &Value) -> Option<Token> {
    match kind {
        ParamType::Address => match v {
            Value::String(s) => H160::from_str(s.trim()).ok().map(Token::Address),
            _ => None,
        },
        ParamType::Uint(_) => match v {
            Value::Number(n) => n.as_u64().map(|x| Token::Uint(EU256::from(x))),
            Value::String(s) => parse_uint(s).map(Token::Uint),
            Value::Bool(b) => Some(Token::Uint(EU256::from(*b as u8))),
            _ => None,
        },
        ParamType::Int(_) => match v {
            Value::Number(n) => n.as_u64().map(|x| Token::Int(EU256::from(x))),
            Value::String(s) => parse_uint(s).map(Token::Int),
            _ => None,
        },
        ParamType::Bool => match v {
            Value::Bool(b) => Some(Token::Bool(*b)),
            Value::String(s) => match s.to_ascii_lowercase().as_str() {
                "true" => Some(Token::Bool(true)),
                "false" => Some(Token::Bool(false)),
                _ => None,
            },
            _ => None,
        },
        ParamType::FixedBytes(n) => match v {
            Value::String(s) if s.starts_with("0x") => {
                let mut b = hex::decode(&s[2..]).ok()?;
                if b.len() > *n {
                    return None;
                }
                // left-pad numbers like 0x00 / 0x01 to bytes32 semantics
                let mut out = vec![0u8; *n - b.len()];
                out.append(&mut b);
                Some(Token::FixedBytes(out))
            }
            _ => None,
        },
        ParamType::Bytes => match v {
            Value::String(s) if s.starts_with("0x") => hex::decode(&s[2..]).ok().map(Token::Bytes),
            _ => None,
        },
        ParamType::String => match v {
            Value::String(s) => Some(Token::String(s.clone())),
            _ => None,
        },
        ParamType::Array(inner) => match v {
            Value::Array(xs) => xs.iter().map(|x| literal_token(inner, x)).collect::<Option<Vec<_>>>().map(Token::Array),
            _ => None,
        },
        ParamType::FixedArray(inner, n) => match v {
            Value::Array(xs) if xs.len() == *n => {
                xs.iter().map(|x| literal_token(inner, x)).collect::<Option<Vec<_>>>().map(Token::FixedArray)
            }
            _ => None,
        },
        ParamType::Tuple(parts) => match v {
            Value::Array(xs) if xs.len() == parts.len() => parts
                .iter()
                .zip(xs)
                .map(|(k, x)| literal_token(k, x))
                .collect::<Option<Vec<_>>>()
                .map(Token::Tuple),
            _ => None,
        },
    }
}

fn default_token(kind: &ParamType) -> Token {
    match kind {
        ParamType::Address => Token::Address(to_h160(attacker())),
        ParamType::Uint(n) if *n < 128 => Token::Uint(EU256::one()),
        ParamType::Uint(_) => Token::Uint(EU256::exp10(21)),
        ParamType::Int(_) => Token::Int(EU256::one()),
        ParamType::Bool => Token::Bool(true),
        ParamType::FixedBytes(n) => Token::FixedBytes(vec![0u8; *n]),
        ParamType::Bytes => Token::Bytes(vec![]),
        ParamType::String => Token::String(String::new()),
        ParamType::Array(_) => Token::Array(vec![]),
        ParamType::FixedArray(inner, n) => Token::FixedArray((0..*n).map(|_| default_token(inner)).collect()),
        ParamType::Tuple(parts) => Token::Tuple(parts.iter().map(default_token).collect()),
    }
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

// ---------------------------------------------------------------------------
// Attack sequences, seeds and mutation
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct AttackCall {
    idx: usize,
    func: Function,
    args: Vec<Token>,
}

type Seq = Vec<AttackCall>;

fn callable(f: &Function) -> bool {
    !matches!(f.state_mutability, StateMutability::View | StateMutability::Pure)
}

struct SeedStats {
    scenarios_total: usize,
    scenarios_with_calls: usize,
    actions_total: usize,
    actions_resolved: usize,
}

fn llm_seeds(world: &World, ctx: &RuntimeContext) -> (Vec<Seq>, SeedStats) {
    let mut seeds = Vec::new();
    let mut st = SeedStats { scenarios_total: 0, scenarios_with_calls: 0, actions_total: 0, actions_resolved: 0 };
    for sc in &ctx.hypotheses.scenarios {
        st.scenarios_total += 1;
        let mut seq = Vec::new();
        for a in &sc.actions {
            if a.chain.eq_ignore_ascii_case("relay") {
                continue; // relay is never attacker-controlled in the official harness
            }
            st.actions_total += 1;
            let Some(cname) = a.contract.as_deref() else { continue };
            let Some(fname_raw) = a.function.as_deref() else { continue };
            let cn = norm(cname);
            let idx = world
                .contracts
                .iter()
                .position(|c| norm(&c.name) == cn || norm(&c.contract) == cn)
                .or_else(|| {
                    world.contracts.iter().position(|c| {
                        let a = norm(&c.contract);
                        !a.is_empty() && (cn.contains(&a) || a.contains(&cn))
                    })
                });
            let Some(idx) = idx else { continue };
            let fname = fname_raw.split('(').next().unwrap_or("").rsplit('.').next().unwrap_or("");
            let fnorm = norm(fname);
            let Some(func) = world.contracts[idx]
                .abi
                .functions()
                .find(|f| callable(f) && norm(&f.name) == fnorm)
                .cloned()
            else {
                continue;
            };
            let args = func
                .inputs
                .iter()
                .map(|p| {
                    let pn = norm(&p.name);
                    let val = a.params.iter().find(|(k, _)| norm(k) == pn).map(|(_, v)| v);
                    val.and_then(|v| llm_value_token(world, &p.kind, v))
                        .unwrap_or_else(|| default_token(&p.kind))
                })
                .collect();
            st.actions_resolved += 1;
            seq.push(AttackCall { idx, func, args });
        }
        if !seq.is_empty() {
            st.scenarios_with_calls += 1;
            seeds.push(seq);
        }
    }
    (seeds, st)
}

fn llm_value_token(world: &World, kind: &ParamType, v: &Value) -> Option<Token> {
    if let (ParamType::Address, Value::String(s)) = (kind, v) {
        let l = s.to_ascii_lowercase();
        if l.contains("attacker") || l.contains("exploiter") || l.contains("recipient") {
            return Some(Token::Address(to_h160(attacker())));
        }
        let n = norm(s);
        if let Some(c) = world.contracts.iter().find(|c| !n.is_empty() && (norm(&c.name) == n || norm(&c.contract) == n)) {
            return Some(Token::Address(to_h160(c.addr)));
        }
    }
    literal_token(kind, v)
}

fn random_call(world: &World, dict: &Dict, rng: &mut StdRng) -> Option<AttackCall> {
    let all: Vec<(usize, Function)> = world
        .contracts
        .iter()
        .enumerate()
        .flat_map(|(i, c)| c.abi.functions().filter(|f| callable(f)).map(move |f| (i, f.clone())))
        .collect();
    if all.is_empty() {
        return None;
    }
    let (idx, func) = all[rng.gen_range(0..all.len())].clone();
    let args = func.inputs.iter().map(|p| random_arg(&p.kind, dict, rng)).collect();
    Some(AttackCall { idx, func, args })
}

/// Split a parameter list at top-level commas (depth-aware for () and []).
fn split_top_level(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '(' | '[' => { depth += 1; cur.push(ch); }
            ')' | ']' => { depth -= 1; cur.push(ch); }
            ',' if depth == 0 => { out.push(cur.trim().to_string()); cur.clear(); }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() { out.push(cur.trim().to_string()); }
    out
}

/// Synthesize a minimal ABI from human-readable signatures (non-tuple params).
fn abi_from_signatures(sigs: &[String]) -> Result<Abi> {
    let mut items: Vec<Value> = Vec::new();
    for sig in sigs {
        let open = sig.find('(').ok_or_else(|| eyre!("signature `{sig}` has no `(`"))?;
        let close = sig.rfind(')').ok_or_else(|| eyre!("signature `{sig}` has no `)`"))?;
        let name = sig[..open].split_whitespace().last().unwrap_or("").to_string();
        if name.is_empty() {
            return Err(eyre!("signature `{sig}` has no function name"));
        }
        let mut inputs: Vec<Value> = Vec::new();
        for (i, p) in split_top_level(&sig[open + 1..close]).into_iter().enumerate() {
            let ty = p.split_whitespace().next().unwrap_or("").to_string();
            if ty.is_empty() {
                continue;
            }
            if ty.starts_with('(') {
                return Err(eyre!("tuple param in `{sig}`; provide an inline `abi` instead"));
            }
            inputs.push(json!({"name": format!("p{i}"), "type": ty}));
        }
        items.push(json!({
            "type": "function",
            "name": name,
            "stateMutability": "nonpayable",
            "inputs": inputs,
            "outputs": [],
        }));
    }
    serde_json::from_value(Value::Array(items)).map_err(|e| eyre!("build abi from signatures: {e}"))
}

/// Parse a hex string (optionally `0x`-prefixed) into a revm U256.
fn u256_from_hex(s: &str) -> Option<U256> {
    let mut h = s.trim().trim_start_matches("0x").to_string();
    if h.is_empty() {
        return Some(U256::ZERO);
    }
    if h.len() % 2 == 1 {
        h.insert(0, '0');
    }
    let bytes = hex::decode(&h).ok()?;
    if bytes.len() > 32 {
        return None;
    }
    let mut buf = [0u8; 32];
    buf[32 - bytes.len()..].copy_from_slice(&bytes);
    Some(U256::from_be_slice(&buf))
}

/// Decode recorded exploit calldata (onchain spec) into single-call seeds.
fn onchain_seeds(world: &World, spec: &OfficialSpec) -> Vec<Seq> {
    let Some(oc) = &spec.onchain else { return Vec::new() };
    let mut seqs = Vec::new();
    for sd in &oc.seeds {
        let Some(idx) = world.contract_index(&sd.contract) else { continue };
        let Ok(data) = hex::decode(sd.calldata.trim().trim_start_matches("0x")) else { continue };
        if data.len() < 4 {
            continue;
        }
        let sel = [data[0], data[1], data[2], data[3]];
        let c = &world.contracts[idx];
        let Some(func) = c.abi.functions().find(|f| f.short_signature() == sel).cloned() else { continue };
        let Ok(args) = func.decode_input(&data[4..]) else { continue };
        seqs.push(vec![AttackCall { idx, func, args }]);
    }
    seqs
}

fn random_seeds(world: &World, rng: &mut StdRng, n: usize) -> Vec<Seq> {
    let dict = Dict::from_world(world);
    (0..n)
        .filter_map(|_| {
            let len = rng.gen_range(1..=4);
            let s: Seq = (0..len).filter_map(|_| random_call(world, &dict, rng)).collect();
            if s.is_empty() { None } else { Some(s) }
        })
        .collect()
}

/// Version of the official-mode result JSON. Version 2 adds
/// `seed_source_requested`, `seed_source_effective` and
/// `seed_fallback_to_random`; `seed_source` keeps its version-1 meaning
/// (the requested seed mode) so earlier result files stay readable.
const OFFICIAL_RESULT_VERSION: u32 = 2;

struct InitialCorpus {
    seqs: Vec<Seq>,
    stats: SeedStats,
    effective: &'static str,
    fallback: bool,
}

/// Build the initial corpus for the requested seed mode.
///
/// `strict` (BRIDGESENTRY_OFFICIAL_STRICT_SEEDS=1, set by the campaign runner)
/// refuses to label a run with a seed source it did not use: an unknown mode,
/// or a requested mode that yields no executable sequence (missing scenarios,
/// or no scenario action maps to a callable fixture function), is an error.
/// Without `strict` the version-1 behaviour is kept for reproducing earlier
/// records: unknown modes are treated as `llm` and an empty corpus falls back
/// to random seeds, now reported as `random_fallback`.
fn build_initial_corpus(
    world: &World,
    ctx: &RuntimeContext,
    seed_mode: &str,
    strict: bool,
    rng: &mut StdRng,
) -> Result<InitialCorpus> {
    let (seqs, stats, effective) = match seed_mode {
        "random" => {
            let s = random_seeds(world, rng, 20);
            let n = s.len();
            (s, SeedStats { scenarios_total: 0, scenarios_with_calls: n, actions_total: 0, actions_resolved: 0 }, "random")
        }
        "llm" => {
            let (s, st) = llm_seeds(world, ctx);
            (s, st, "llm")
        }
        other => {
            if strict {
                return Err(eyre!(
                    "official mode: unknown BRIDGESENTRY_OFFICIAL_SEEDS={other:?} (expected `llm` or `random`)"
                ));
            }
            let (s, st) = llm_seeds(world, ctx);
            (s, st, "llm")
        }
    };
    if !seqs.is_empty() {
        return Ok(InitialCorpus { seqs, stats, effective, fallback: false });
    }
    if strict {
        return Err(eyre!(
            "official mode: requested `{seed_mode}` seeds but none map to a callable fixture function \
             (scenarios_total={}, actions_total={}, actions_resolved={}); refusing to substitute random seeds",
            stats.scenarios_total,
            stats.actions_total,
            stats.actions_resolved
        ));
    }
    Ok(InitialCorpus { seqs: random_seeds(world, rng, 20), stats, effective: "random_fallback", fallback: true })
}

/// Mutation vocabulary derived from the fixture itself: the addresses in play
/// (attacker + deployed contracts), boundary amounts and small opcodes, the
/// function signatures of the fixture contracts, and 32-byte words. This is the
/// same information a real adversary or the LLM scenario generator has; it lets
/// the search assemble ABI-encoded `bytes` payloads and method-name `string`
/// arguments (e.g. a cross-chain message selecting a target function), which a
/// raw-byte mutator cannot synthesize. It encodes no fixture-specific exploit.
struct Dict {
    words: Vec<[u8; 32]>,
    encodings: Vec<Vec<u8>>,
    addresses: Vec<Address>,
    amounts: Vec<EU256>,
    method_sigs: Vec<String>,
}

impl Dict {
    fn from_world(world: &World) -> Dict {
        let mut addresses = vec![attacker()];
        addresses.extend(world.contracts.iter().map(|c| c.addr));
        let mut amounts: Vec<EU256> = (0u64..8).map(EU256::from).collect();
        for v in [
            EU256::exp10(18),
            EU256::exp10(21),
            EU256::exp10(23),
            EU256::exp10(24),
            EU256::from(u128::MAX),
        ] {
            amounts.push(v);
        }
        // The documented exploit drain amount (500000e18) is deliberately NOT
        // seeded here: adding the exact solution amount to the vocabulary would
        // leak the documented exploit into the search. The search must reach a
        // draining amount from the generic boundary values above (powers of ten
        // up to 1e24 and u128::MAX) or by mutation. See A-0 / SPEC 2026-11-12.
        let mut method_sigs: Vec<String> = Vec::new();
        for c in &world.contracts {
            for f in c.abi.functions().filter(|f| callable(f)) {
                method_sigs.push(f.signature());
            }
        }
        method_sigs.sort();
        method_sigs.dedup();
        let mut words: Vec<[u8; 32]> = Vec::new();
        for a in &addresses {
            let mut w = [0u8; 32];
            w[12..].copy_from_slice(&to_h160(*a).0);
            words.push(w);
        }
        for v in &amounts {
            let mut w = [0u8; 32];
            v.to_big_endian(&mut w);
            words.push(w);
        }
        Dict { words, encodings: Vec::new(), addresses, amounts, method_sigs }
    }

    /// Build an ABI-encoded `bytes` blob from 1..=4 vocabulary tokens
    /// (addresses or amounts). Reaches structured payloads that a protocol
    /// decodes as `abi.decode(data, (...))`.
    fn rand_abi_bytes(&self, rng: &mut StdRng) -> Vec<u8> {
        let arity = rng.gen_range(1..=4);
        let toks: Vec<Token> = (0..arity)
            .map(|_| {
                if rng.gen_bool(0.5) && !self.addresses.is_empty() {
                    Token::Address(to_h160(self.addresses[rng.gen_range(0..self.addresses.len())]))
                } else {
                    Token::Uint(self.amounts[rng.gen_range(0..self.amounts.len())])
                }
            })
            .collect();
        ethers_core::abi::encode(&toks)
    }

    fn rand_method_sig(&self, rng: &mut StdRng) -> Option<String> {
        if self.method_sigs.is_empty() {
            None
        } else {
            Some(self.method_sigs[rng.gen_range(0..self.method_sigs.len())].clone())
        }
    }
}

/// Vocabulary-aware argument for a fresh random call, so random seeds explore
/// structured payloads and method-name strings, not just empty/default values.
fn random_arg(kind: &ParamType, dict: &Dict, rng: &mut StdRng) -> Token {
    match kind {
        ParamType::Address => Token::Address(to_h160(dict.addresses[rng.gen_range(0..dict.addresses.len())])),
        ParamType::Uint(n) => Token::Uint(mask_width(dict.amounts[rng.gen_range(0..dict.amounts.len())], &ParamType::Uint(*n))),
        ParamType::Bytes => {
            if rng.gen_bool(0.75) {
                Token::Bytes(dict.rand_abi_bytes(rng))
            } else {
                Token::Bytes(Vec::new())
            }
        }
        ParamType::String => dict.rand_method_sig(rng).map(Token::String).unwrap_or_else(|| Token::String(String::new())),
        ParamType::FixedBytes(n) => {
            let mut b = vec![0u8; *n];
            if rng.gen_bool(0.5) {
                rng.fill(&mut b[..]);
            }
            Token::FixedBytes(b)
        }
        _ => default_token(kind),
    }
}

fn mask_width(v: EU256, kind: &ParamType) -> EU256 {
    match kind {
        ParamType::Uint(n) | ParamType::Int(n) if *n < 256 => v & ((EU256::one() << *n) - 1),
        _ => v,
    }
}

fn mutate_token(t: &Token, kind: &ParamType, world: &World, dict: &Dict, rng: &mut StdRng) -> Token {
    match mutate_token_raw(t, kind, world, dict, rng) {
        Token::Uint(v) => Token::Uint(mask_width(v, kind)),
        Token::Int(v) => Token::Int(mask_width(v, kind)),
        other => other,
    }
}

fn mutate_token_raw(t: &Token, kind: &ParamType, world: &World, dict: &Dict, rng: &mut StdRng) -> Token {
    match t {
        Token::Uint(x) => {
            let choices = [
                EU256::zero(),
                EU256::one(),
                EU256::exp10(18),
                EU256::exp10(21),
                EU256::exp10(24),
                EU256::from(u128::MAX),
                x.saturating_mul(EU256::from(2u8)),
                *x / 2,
                EU256::from(rng.gen::<u64>()),
            ];
            if !dict.words.is_empty() && rng.gen_bool(0.2) {
                return Token::Uint(EU256::from_big_endian(&dict.words[rng.gen_range(0..dict.words.len())]));
            }
            Token::Uint(choices[rng.gen_range(0..choices.len())])
        }
        Token::Int(_) => Token::Int(EU256::from(rng.gen::<u32>())),
        Token::Address(_) => {
            let mut opts = vec![to_h160(attacker()), H160::zero()];
            opts.extend(world.contracts.iter().map(|c| to_h160(c.addr)));
            Token::Address(opts[rng.gen_range(0..opts.len())])
        }
        Token::Bool(b) => Token::Bool(!b),
        Token::FixedBytes(b) => {
            let n = b.len();
            let pick = rng.gen_range(0..4);
            let mut out = vec![0u8; n];
            match pick {
                0 => {}
                1 => out[n - 1] = 1,
                2 if !dict.words.is_empty() => {
                    let w = dict.words[rng.gen_range(0..dict.words.len())];
                    out.copy_from_slice(&w[32 - n..]);
                }
                _ => rng.fill(&mut out[..]),
            }
            Token::FixedBytes(out)
        }
        Token::Bytes(_) => {
            let r = rng.gen_range(0u8..10);
            if r < 4 {
                Token::Bytes(dict.rand_abi_bytes(rng))
            } else if !dict.encodings.is_empty() && r < 7 {
                Token::Bytes(dict.encodings[rng.gen_range(0..dict.encodings.len())].clone())
            } else {
                let mut out = vec![0u8; 32 * rng.gen_range(0..4)];
                rng.fill(&mut out[..]);
                Token::Bytes(out)
            }
        }
        Token::String(_) => match dict.rand_method_sig(rng) {
            Some(sig) if rng.gen_bool(0.7) => Token::String(sig),
            _ => t.clone(),
        },
        Token::Tuple(parts) if !parts.is_empty() => {
            let mut p = parts.clone();
            let i = rng.gen_range(0..p.len());
            let k = match kind {
                ParamType::Tuple(ks) if i < ks.len() => ks[i].clone(),
                _ => ParamType::Uint(256),
            };
            p[i] = mutate_token(&p[i], &k, world, dict, rng);
            Token::Tuple(p)
        }
        Token::Array(xs) => {
            let mut xs = xs.clone();
            if xs.is_empty() || rng.gen_bool(0.3) {
                xs.push(Token::Uint(EU256::one()));
            }
            Token::Array(xs)
        }
        other => other.clone(),
    }
}

fn mutate_seq(seq: &Seq, world: &World, dict: &Dict, rng: &mut StdRng) -> Seq {
    let mut s = seq.clone();
    for _ in 0..rng.gen_range(1..=3) {
        match rng.gen_range(0..10) {
            0 | 1 if s.len() < 8 => {
                if let Some(c) = random_call(world, dict, rng) {
                    let pos = rng.gen_range(0..=s.len());
                    s.insert(pos, c);
                }
            }
            2 if s.len() > 1 => {
                let i = rng.gen_range(0..s.len());
                s.remove(i);
            }
            3 if !s.is_empty() && s.len() < 8 => {
                let i = rng.gen_range(0..s.len());
                let c = s[i].clone();
                s.insert(i, c);
            }
            _ if !s.is_empty() => {
                let i = rng.gen_range(0..s.len());
                if !s[i].args.is_empty() {
                    let j = rng.gen_range(0..s[i].args.len());
                    let k = s[i].func.inputs[j].kind.clone();
                    s[i].args[j] = mutate_token(&s[i].args[j], &k, world, dict, rng);
                }
            }
            _ => {}
        }
    }
    s
}

// ---------------------------------------------------------------------------
// ATG-aware mutation (Section 4 "ATG-aware mutation"): mutation biased by the
// Atomic Transfer Graph so inserted calls follow functions that are adjacent in
// the graph, instead of the uniform-random insertion of `mutate_seq`. Evaluated
// as an ablation under the execution-only oracle; enable with
// BRIDGESENTRY_ATG_MUTATION=1. The success criterion is unchanged.
// ---------------------------------------------------------------------------

/// Function name from an ATG `function_signature` or a node `functions` entry:
/// the token before the first `(`, with any leading return type dropped
/// ("deposit(address,uint256)" -> "deposit").
fn atg_fn_name(sig: &str) -> String {
    sig.split('(')
        .next()
        .unwrap_or("")
        .trim()
        .rsplit(' ')
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Adjacency over fixture function names derived from the ATG: a function is
/// adjacent to another when an edge carrying the first ends at a node from which
/// an edge carrying the second departs, or when both appear on the same node.
fn build_atg_adjacency(atg: &crate::types::AtgGraph) -> HashMap<String, Vec<String>> {
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    for e1 in &atg.edges {
        let f1 = atg_fn_name(&e1.function_signature);
        if f1.is_empty() {
            continue;
        }
        for e2 in &atg.edges {
            if e1.edge_id == e2.edge_id || e1.dst != e2.src {
                continue;
            }
            let f2 = atg_fn_name(&e2.function_signature);
            if !f2.is_empty() && f2 != f1 {
                adj.entry(f1.clone()).or_default().push(f2);
            }
        }
    }
    for n in &atg.nodes {
        let fns: Vec<String> =
            n.functions.iter().map(|s| atg_fn_name(s)).filter(|s| !s.is_empty()).collect();
        for a in &fns {
            for b in &fns {
                if a != b {
                    adj.entry(a.clone()).or_default().push(b.clone());
                }
            }
        }
    }
    for v in adj.values_mut() {
        v.sort();
        v.dedup();
    }
    adj
}

/// Pick a callable fixture function that is ATG-adjacent to one already present
/// in `recent`; fall back to a uniform random call when the ATG offers no
/// adjacent callable (sparse ATG, or none of the adjacent names is callable).
fn random_call_atg(
    world: &World,
    dict: &Dict,
    adj: &HashMap<String, Vec<String>>,
    recent: &[String],
    rng: &mut StdRng,
) -> Option<AttackCall> {
    let mut wanted: Vec<String> = Vec::new();
    for r in recent {
        if let Some(a) = adj.get(&atg_fn_name(r)) {
            wanted.extend(a.iter().cloned());
        }
    }
    if !wanted.is_empty() {
        let all: Vec<(usize, Function)> = world
            .contracts
            .iter()
            .enumerate()
            .flat_map(|(i, c)| c.abi.functions().filter(|f| callable(f)).map(move |f| (i, f.clone())))
            .filter(|(_, f)| wanted.iter().any(|w| norm(w) == norm(&f.name)))
            .collect();
        if !all.is_empty() {
            let (idx, func) = all[rng.gen_range(0..all.len())].clone();
            let args = func.inputs.iter().map(|p| random_arg(&p.kind, dict, rng)).collect();
            return Some(AttackCall { idx, func, args });
        }
    }
    random_call(world, dict, rng)
}

/// ATG-aware counterpart of [`mutate_seq`]: identical operators, but insertion
/// prefers (70% of the time) a call that is ATG-adjacent to a call already in
/// the sequence, so the mutant tends to follow the graph's causal flow.
fn mutate_seq_atg(
    seq: &Seq,
    world: &World,
    dict: &Dict,
    adj: &HashMap<String, Vec<String>>,
    rng: &mut StdRng,
) -> Seq {
    let mut s = seq.clone();
    for _ in 0..rng.gen_range(1..=3) {
        let recent: Vec<String> = s.iter().map(|c| c.func.name.clone()).collect();
        match rng.gen_range(0..10) {
            0 | 1 if s.len() < 8 => {
                let c = if rng.gen_bool(0.7) {
                    random_call_atg(world, dict, adj, &recent, rng)
                } else {
                    random_call(world, dict, rng)
                };
                if let Some(c) = c {
                    let pos = rng.gen_range(0..=s.len());
                    s.insert(pos, c);
                }
            }
            2 if s.len() > 1 => {
                let i = rng.gen_range(0..s.len());
                s.remove(i);
            }
            3 if !s.is_empty() && s.len() < 8 => {
                let i = rng.gen_range(0..s.len());
                let c = s[i].clone();
                s.insert(i, c);
            }
            _ if !s.is_empty() => {
                let i = rng.gen_range(0..s.len());
                if !s[i].args.is_empty() {
                    let j = rng.gen_range(0..s[i].args.len());
                    let k = s[i].func.inputs[j].kind.clone();
                    s[i].args[j] = mutate_token(&s[i].args[j], &k, world, dict, rng);
                }
            }
            _ => {}
        }
    }
    s
}

// ---------------------------------------------------------------------------
// Execution-derived oracle
// ---------------------------------------------------------------------------

struct TraceResult {
    records: Vec<TxRecord>,
    gains: BTreeMap<String, EU256>,
    gain_entries: Vec<(String, Side, Kind)>,
    fixture_pcs: usize,
}

fn transfer_topic() -> [u8; 32] {
    keccak256(b"Transfer(address,address,uint256)").0
}

fn run_trace(world: &mut World, spec: &OfficialSpec, seq: &Seq, cov: &mut CoverageTracker) -> TraceResult {
    world.dual.restore_snapshot(world.base.clone().expect("base snapshot"));
    let mut records = Vec::new();
    for call in seq {
        match world.execute_call(spec, call.idx, &call.func, &call.args, attacker(), cov, Kind::Attack) {
            Ok(r) => records.extend(r),
            Err(_) => continue,
        }
    }
    let topic = transfer_topic();
    let mut inflow: BTreeMap<String, EU256> = BTreeMap::new();
    let mut outflow: BTreeMap<String, EU256> = BTreeMap::new();
    let mut gain_entries = Vec::new();
    for r in &records {
        for log in &r.logs {
            let t = log.topics();
            if t.len() != 3 || t[0].0 != topic || log.data.data.len() < 32 {
                continue;
            }
            let from = Address::from_slice(&t[1].0[12..]);
            let to = Address::from_slice(&t[2].0[12..]);
            let val = EU256::from_big_endian(&log.data.data[..32]);
            let asset = world
                .asset_of
                .get(&(r.side, log.address))
                .cloned()
                .unwrap_or_else(|| format!("{}:{:#x}", r.side.as_str(), log.address));
            let fa = world.is_attacker(from);
            let ta = world.is_attacker(to);
            if ta && !fa {
                let e = inflow.entry(asset.clone()).or_default();
                *e = e.saturating_add(val);
                gain_entries.push((r.entry.clone(), r.side, r.kind));
            } else if fa && !ta {
                let e = outflow.entry(asset).or_default();
                *e = e.saturating_add(val);
            }
        }
    }
    let mut gains = BTreeMap::new();
    for (asset, inn) in &inflow {
        let out = outflow.get(asset).copied().unwrap_or_default();
        if *inn > out {
            gains.insert(asset.clone(), *inn - out);
        }
    }
    let fixture_pcs = records.iter().map(|r| r.fixture_pcs).sum();
    TraceResult { records, gains, gain_entries, fixture_pcs }
}

/// Recompute the execution-only gain ledger over a set of records, optionally
/// dropping every log committed on one chain side. Dropping the source side
/// models a source-chain reorganization: the destination release remains while
/// the matching source lock is rolled back, so a benign cross-chain transfer
/// that nets to zero under synchronized execution becomes a positive gain. Used
/// only by the reorg demonstration; the normal oracle keeps every record.
fn gains_from_records(world: &World, records: &[TxRecord], skip: Option<Side>) -> BTreeMap<String, EU256> {
    let topic = transfer_topic();
    let mut inflow: BTreeMap<String, EU256> = BTreeMap::new();
    let mut outflow: BTreeMap<String, EU256> = BTreeMap::new();
    for r in records {
        if Some(r.side) == skip {
            continue;
        }
        for log in &r.logs {
            let t = log.topics();
            if t.len() != 3 || t[0].0 != topic || log.data.data.len() < 32 {
                continue;
            }
            let from = Address::from_slice(&t[1].0[12..]);
            let to = Address::from_slice(&t[2].0[12..]);
            let val = EU256::from_big_endian(&log.data.data[..32]);
            let asset = world
                .asset_of
                .get(&(r.side, log.address))
                .cloned()
                .unwrap_or_else(|| format!("{}:{:#x}", r.side.as_str(), log.address));
            let fa = world.is_attacker(from);
            let ta = world.is_attacker(to);
            if ta && !fa {
                let e = inflow.entry(asset).or_default();
                *e = e.saturating_add(val);
            } else if fa && !ta {
                let e = outflow.entry(asset).or_default();
                *e = e.saturating_add(val);
            }
        }
    }
    let mut gains = BTreeMap::new();
    for (asset, inn) in &inflow {
        let out = outflow.get(asset).copied().unwrap_or_default();
        if *inn > out {
            gains.insert(asset.clone(), *inn - out);
        }
    }
    gains
}

fn status(b: bool) -> ObservationStatus {
    if b { ObservationStatus::Pass } else { ObservationStatus::Fail }
}

fn seq_json(world: &World, seq: &Seq) -> Value {
    Value::Array(
        seq.iter()
            .map(|c| {
                let d = &world.contracts[c.idx];
                json!({
                    "side": d.side.as_str(),
                    "contract": d.name,
                    "function": c.func.signature(),
                    "calldata": format!("0x{}", hex::encode(c.func.encode_input(&c.args).unwrap_or_default())),
                })
            })
            .collect(),
    )
}

fn gains_json(g: &BTreeMap<String, EU256>) -> Value {
    Value::Object(g.iter().map(|(k, v)| (k.clone(), Value::String(v.to_string()))).collect())
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Evaluate the seven Option-A exploit gates for one candidate trace, exactly
/// as the campaign does: target bytecode executed, material state change,
/// causal path through a release entrypoint or the relay, capability
/// compliance (faithful relay only), replayability, impact, and rejection by
/// the paired patched variant. `validate` gates the replay and patched-control
/// runs. Returns the finalized gates and the patched-control note. Shared by
/// run_official and the deterministic fixture tests so the tests check the same
/// thing the campaign records.
fn gate_candidate(
    world: &mut World,
    spec: &OfficialSpec,
    release: &HashSet<&str>,
    seq: &Seq,
    res: &TraceResult,
    patched_world: Option<&mut World>,
    addresses_match: Option<bool>,
    validate: bool,
) -> (ExploitEvidenceGates, Value) {
    let gates = ExploitEvidenceGates {
        target_bytecode_executed: status(res.fixture_pcs > 0),
        material_state_change: status(!res.gains.is_empty()),
        ..ExploitEvidenceGates::default()
    };
    let mut sup = SupplementalExploitEvidence::default();
    let via_protocol = res.gain_entries.iter().any(|(entry, side, kind)| {
        *kind == Kind::Relay || (release.contains(entry.as_str()) && (!spec.cross_chain || *side == Side::Dest))
    });
    sup.causal_path_valid = status(via_protocol);
    sup.capability_compliant = ObservationStatus::Pass; // faithful relay only, attacker never impersonates roles
    sup.impact_demonstrated = status(!res.gains.is_empty());
    let mut patched_note = Value::Null;
    if validate {
        let mut scratch = CoverageTracker::default();
        let replay = run_trace(world, spec, seq, &mut scratch);
        sup.replayable = status(replay.gains == res.gains);
        match (patched_world, addresses_match) {
            (Some(pw), Some(true)) => {
                let pr = run_trace(pw, spec, seq, &mut scratch);
                sup.patched_rejected = status(pr.gains.is_empty());
                patched_note = json!({"patched_gain": gains_json(&pr.gains)});
            }
            (Some(_), _) => {
                patched_note = json!({"error": "patched deployment addresses differ from vulnerable deployment"});
            }
            _ => {}
        }
    }
    (finalize_exploit_evidence(gates, sup), patched_note)
}

pub fn run_official(ctx: &RuntimeContext) -> Result<Value> {
    let bench_dir = ctx
        .contract_plan
        .benchmark_dir
        .clone()
        .ok_or_else(|| eyre!("official mode: cannot locate benchmark directory from --atg path"))?;
    let spec_file = std::env::var("BRIDGESENTRY_OFFICIAL_SPEC").unwrap_or_else(|_| "spec.json".into());
    let spec_path = bench_dir.join("official").join(&spec_file);
    let spec: OfficialSpec = serde_json::from_str(
        &std::fs::read_to_string(&spec_path).map_err(|e| eyre!("official mode needs {}: {e}", spec_path.display()))?,
    )?;
    let variant = std::env::var("BRIDGESENTRY_OFFICIAL_VARIANT").unwrap_or_else(|_| "vulnerable".into());
    let seed_mode = std::env::var("BRIDGESENTRY_OFFICIAL_SEEDS").unwrap_or_else(|_| "llm".into());
    let max_validate: usize = std::env::var("BRIDGESENTRY_OFFICIAL_MAX_VALIDATE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let seed = ctx.config.random_seed.unwrap_or(42);
    let mut rng = StdRng::seed_from_u64(seed);
    let budget = ctx.config.time_budget_s as f64;

    let t_setup = Instant::now();
    let mut world = World::build(ctx, &spec, &bench_dir, &variant)?;
    let setup_s = t_setup.elapsed().as_secs_f64();

    let strict_seeds = std::env::var("BRIDGESENTRY_OFFICIAL_STRICT_SEEDS").ok().as_deref() == Some("1");
    let atg_aware_mutation = std::env::var("BRIDGESENTRY_ATG_MUTATION").ok().as_deref() == Some("1");
    let atg_adj = if atg_aware_mutation {
        build_atg_adjacency(&ctx.atg)
    } else {
        std::collections::HashMap::new()
    };
    let InitialCorpus { seqs: mut corpus, stats: seed_stats, effective: seed_effective, fallback: seed_fallback } =
        build_initial_corpus(&world, ctx, &seed_mode, strict_seeds, &mut rng)?;
    // On-chain mode: prepend recorded real exploit calldata as seeds.
    if spec.onchain.is_some() {
        for sq in onchain_seeds(&world, &spec).into_iter().rev() {
            corpus.insert(0, sq);
        }
    }
    let initial_corpus = corpus.len();

    // A6: source-chain reorganization demonstration (gated, returns early).
    // Runs the first corpus sequence (a legitimate transfer) once and compares
    // the execution-only oracle under synchronized execution against a modeled
    // source reorg that drops the source-committed transfers while the
    // destination release stands. Exercises the per-chain snapshot primitive
    // `restore_source_only`, which a single global snapshot cannot express.
    if std::env::var("BRIDGESENTRY_OFFICIAL_REORG").as_deref() == Ok("source") {
        let base = world.base.clone().expect("base snapshot");
        let seq = corpus.first().cloned().unwrap_or_default();
        world.dual.restore_snapshot(base.clone());
        let mut rcov = CoverageTracker::default();
        let mut records = Vec::new();
        for call in &seq {
            if let Ok(r) = world.execute_call(&spec, call.idx, &call.func, &call.args, attacker(), &mut rcov, Kind::Attack) {
                records.extend(r);
            }
        }
        let synchronized = gains_from_records(&world, &records, None);
        let source_reorged = gains_from_records(&world, &records, Some(Side::Source));
        // Roll back only the source chain: the source lock is undone while the
        // destination release remains, the state that makes the reorg gain real.
        world.dual.restore_source_only(&base);
        let fmt = |m: &BTreeMap<String, EU256>| -> Value {
            Value::Object(m.iter().map(|(k, v)| (k.clone(), json!(v.to_string()))).collect())
        };
        return Ok(json!({
            "reorg_demo": "source",
            "fixture_id": spec.fixture_id,
            "evaluation_mode": "official",
            "variant": variant,
            "transfers_executed": records.len(),
            "synchronized_gains": fmt(&synchronized),
            "source_reorged_gains": fmt(&source_reorged),
            "note": "Synchronized dual-chain execution nets the source lock against the destination release, so a legitimate transfer yields no gain. A source-chain reorganization that drops the source-committed transfers leaves the destination release unbacked, a positive gain that a single global snapshot cannot represent; restore_source_only rolls back only the source chain.",
        }));
    }

    let mut dict = Dict::from_world(&world);
    for seq in &corpus {
        for c in seq {
            for a in &c.args {
                if let Token::Tuple(_) = a {
                    dict.encodings.push(ethers_core::abi::encode(&[a.clone()]));
                }
            }
        }
    }

    let mut cov = CoverageTracker::default();
    let mut candidates: Vec<(String, f64, Seq, TraceResult)> = Vec::new();
    let mut seen_keys = HashSet::new();
    let start = Instant::now();
    let mut iterations = 0u64;
    let mut seed_queue: Vec<Seq> = corpus.clone();

    while start.elapsed().as_secs_f64() < budget {
        let seq = if let Some(s) = seed_queue.pop() {
            s // execute every seed unmodified first
        } else {
            let base = if rng.gen_bool(0.5) && corpus.len() > initial_corpus {
                &corpus[rng.gen_range(initial_corpus..corpus.len())]
            } else {
                &corpus[rng.gen_range(0..corpus.len())]
            };
            if atg_aware_mutation {
                mutate_seq_atg(base, &world, &dict, &atg_adj, &mut rng)
            } else {
                mutate_seq(base, &world, &dict, &mut rng)
            }
        };
        let before = cov.unique_pc_count();
        let res = run_trace(&mut world, &spec, &seq, &mut cov);
        iterations += 1;
        for r in &res.records {
            for log in &r.logs {
                for t in log.topics().iter().skip(1) {
                    if dict.words.len() < 4096 {
                        dict.words.push(t.0);
                    }
                }
            }
        }
        for c in &seq {
            for a in &c.args {
                if matches!(a, Token::Tuple(_)) && dict.encodings.len() < 1024 {
                    dict.encodings.push(ethers_core::abi::encode(&[a.clone()]));
                }
            }
        }
        if cov.unique_pc_count() > before && corpus.len() < 1024 {
            corpus.push(seq.clone());
        }
        if !res.gains.is_empty() {
            // One candidate per (assets gained, protocol entrypoints that paid out):
            // i.e. per distinct root-cause path, not per call sequence.
            let mut entries: Vec<String> = res.gain_entries.iter().map(|(e, sd, k)| format!("{e}@{}:{k:?}", sd.as_str())).collect();
            entries.sort();
            entries.dedup();
            let key = format!("{}|{}", res.gains.keys().cloned().collect::<Vec<_>>().join(","), entries.join("+"));
            if seen_keys.insert(key.clone()) {
                candidates.push((key, start.elapsed().as_secs_f64(), seq.clone(), res));
            }
        }
    }
    let fuzz_s = start.elapsed().as_secs_f64();

    // ---- validation ------------------------------------------------------
    let mut patched_world = if variant == "vulnerable" && spec.variants.contains_key("patched") {
        match World::build(ctx, &spec, &bench_dir, "patched") {
            Ok(w) => Some(w),
            Err(e) => {
                eprintln!("WARNING: patched variant could not be built: {e}");
                None
            }
        }
    } else {
        None
    };
    let addresses_match = patched_world.as_ref().map(|pw| {
        pw.contracts.len() == world.contracts.len()
            && pw.contracts.iter().zip(&world.contracts).all(|(a, b)| a.addr == b.addr && a.name == b.name)
    });

    let release: HashSet<&str> = spec.release_entrypoints.iter().map(|s| s.as_str()).collect();
    let mut cand_json = Vec::new();
    let mut first_valid: Option<f64> = None;
    let mut n_valid = 0usize;
    for (i, (key, t, seq, res)) in candidates.iter().enumerate() {
        let (gates, patched_note) =
            gate_candidate(&mut world, &spec, &release, seq, res, patched_world.as_mut(), addresses_match, i < max_validate);
        let valid = gates.is_valid_exploit();
        if valid {
            n_valid += 1;
            first_valid = Some(first_valid.map_or(*t, |f: f64| f.min(*t)));
        }
        cand_json.push(json!({
            "key": key,
            "detected_at_s": t,
            "gain": gains_json(&res.gains),
            "gain_entrypoints": res.gain_entries.iter().map(|(e, s, k)| format!("{e}@{}:{k:?}", s.as_str())).collect::<Vec<_>>(),
            "trace": seq_json(&world, seq),
            "gates": serde_json::to_value(&gates)?,
            "valid_exploit": valid,
            "validated": i < max_validate,
            "patched_control": patched_note,
        }));
    }

    // CoverageTracker keys are (address, pc) without a chain id, and both
    // chains share the deployer nonce sequence, so report the combined count.
    let fixture_pcs = cov.touched.iter().filter(|(a, _)| world.contracts.iter().any(|c| c.addr == *a)).count();

    Ok(json!({
        "evaluation_mode": "official",
        "oracle": "execution_only_asset_conservation",
        "fixture_id": spec.fixture_id,
        "variant": variant,
        "seed_source": seed_mode,
        "official_result_version": OFFICIAL_RESULT_VERSION,
        "seed_source_requested": seed_mode,
        "seed_source_effective": seed_effective,
        "seed_fallback_to_random": seed_fallback,
        "atg_aware_mutation": atg_aware_mutation,
        "seed": seed,
        "time_budget_s": budget,
        "setup_s": setup_s,
        "fuzz_s": fuzz_s,
        "iterations": iterations,
        "corpus_initial": initial_corpus,
        "corpus_final": corpus.len(),
        "coverage": {"fixture_unique_pcs": fixture_pcs},
        "semantic_resolution": {
            "scenarios_total": seed_stats.scenarios_total,
            "scenarios_with_calls": seed_stats.scenarios_with_calls,
            "actions_total": seed_stats.actions_total,
            "actions_resolved": seed_stats.actions_resolved,
        },
        "required_offchain_capability": spec.required_offchain_capability,
        "candidates_total": candidates.len(),
        "first_candidate_s": candidates.iter().map(|c| c.1).fold(None, |a: Option<f64>, x| Some(a.map_or(x, |y| y.min(x)))),
        "valid_exploits": n_valid,
        "first_valid_exploit_s": first_valid,
        "patched_addresses_match": addresses_match,
        "deploy_log": world.deploy_log,
        "candidates": cand_json,
    }))
}

// ---------------------------------------------------------------------------
// Deterministic fixture tests
//
// These tests prove each Option-A official fixture reproduces the documented
// root cause, independently of whether the fuzzer's random/LLM search happens
// to find it. For every fixture we build the `vulnerable` and `patched`
// worlds with the real `World::build`, replay the recorded attack sequence
// with the real `run_trace`, and assert:
//   * vulnerable -> the attacker-controlled set ends with a positive net
//     balance in a paired asset (execution-derived gain > 0);
//   * patched    -> no gain.
//
// The dual-EVM is backed by an in-process JSON-RPC stub that mirrors
// `scripts/official/empty_rpc.py` (empty chain state at any block), so the
// tests are hermetic: no network, no external process, no mainnet fork. They
// require solc 0.8.20 on PATH (same tool the official runner needs). A missing
// or different compiler FAILS the test; only BRIDGESENTRY_ALLOW_MISSING_SOLC=1
// turns that into an explicit "SKIPPED (not evidence)" message.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod fixture_tests {
    use super::*;
    use crate::config::{BaselineMode, RuntimeContext};
    use crate::contract_loader::ContractPlan;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::OnceLock;

    // ---- in-process empty JSON-RPC (mirror of empty_rpc.py) ---------------
    fn zero32() -> String {
        format!("0x{}", "00".repeat(32))
    }

    fn block_json(param: Option<&Value>) -> Value {
        let n = param
            .and_then(|p| p.as_str())
            .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
            .unwrap_or(30_000_000);
        json!({
            "number": format!("0x{n:x}"),
            "hash": format!("0x{n:064x}"),
            "parentHash": zero32(),
            "nonce": "0x0000000000000000",
            "sha3Uncles": zero32(),
            "logsBloom": format!("0x{}", "00".repeat(256)),
            "transactionsRoot": zero32(),
            "stateRoot": zero32(),
            "receiptsRoot": zero32(),
            "miner": format!("0x{}", "00".repeat(20)),
            "difficulty": "0x0",
            "totalDifficulty": "0x0",
            "extraData": "0x",
            "size": "0x0",
            "gasLimit": format!("0x{:x}", 30_000_000u64),
            "gasUsed": "0x0",
            "timestamp": format!("0x{:x}", 1_659_312_000u64),
            "transactions": [],
            "uncles": [],
            "baseFeePerGas": "0x1",
            "mixHash": zero32(),
        })
    }

    fn rpc_answer_one(method: &str, params: &Value) -> Value {
        match method {
            "eth_chainId" => json!("0x1"),
            "net_version" => json!("1"),
            "eth_blockNumber" => json!(format!("0x{:x}", 30_000_000u64)),
            "eth_getBalance" | "eth_getTransactionCount" => json!("0x0"),
            "eth_getCode" => json!("0x"),
            "eth_getStorageAt" => json!(zero32()),
            "eth_gasPrice" => json!("0x1"),
            "eth_getBlockByNumber" => block_json(params.get(0)),
            "eth_getBlockByHash" => block_json(None),
            _ => Value::Null,
        }
    }

    fn rpc_answer(body: &[u8]) -> Vec<u8> {
        let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let one = |req: &Value| -> Value {
            let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
            let params = req.get("params").cloned().unwrap_or(Value::Array(vec![]));
            json!({"jsonrpc": "2.0", "id": req.get("id").cloned().unwrap_or(Value::Null),
                   "result": rpc_answer_one(method, &params)})
        };
        let resp = match &parsed {
            Value::Array(reqs) => Value::Array(reqs.iter().map(one).collect()),
            other => one(other),
        };
        serde_json::to_vec(&resp).unwrap_or_default()
    }

    fn handle_conn(mut stream: TcpStream) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p + 4;
            }
            match stream.read(&mut tmp) {
                Ok(0) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(_) => return,
            }
        };
        let headers = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
        let clen = headers
            .lines()
            .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
            .unwrap_or(0);
        while buf.len() < header_end + clen {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(_) => break,
            }
        }
        let body = &buf[header_end..(header_end + clen).min(buf.len())];
        let data = rpc_answer(body);
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&data);
        let _ = stream.flush();
    }

    fn empty_rpc_url() -> String {
        static URL: OnceLock<String> = OnceLock::new();
        URL.get_or_init(|| {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind rpc stub");
            let addr = listener.local_addr().expect("local_addr");
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if let Ok(s) = stream {
                        std::thread::spawn(move || handle_conn(s));
                    }
                }
            });
            format!("http://{addr}")
        })
        .clone()
    }

    // ---- fixture harness --------------------------------------------------
    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    /// Fixture tests need solc 0.8.20. A missing or different solc fails the
    /// test unless BRIDGESENTRY_ALLOW_MISSING_SOLC=1 is set explicitly, in
    /// which case the test is reported as skipped and is not evidence.
    fn require_solc(what: &str) -> bool {
        let version = Command::new("solc")
            .arg("--version")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string());
        if version.as_deref().map_or(false, |v| v.contains("Version: 0.8.20+")) {
            return true;
        }
        if std::env::var("BRIDGESENTRY_ALLOW_MISSING_SOLC").ok().as_deref() == Some("1") {
            eprintln!("SKIPPED (not evidence) {what}: solc 0.8.20 not on PATH (found: {version:?})");
            return false;
        }
        panic!(
            "{what}: fixture tests require solc 0.8.20 on PATH (found: {version:?}); \
             set BRIDGESENTRY_ALLOW_MISSING_SOLC=1 only to skip knowingly"
        );
    }

    fn test_ctx() -> RuntimeContext {
        let rpc = empty_rpc_url();
        RuntimeContext {
            config: serde_json::from_value(json!({
                "atg_path": "", "scenarios_path": "", "output_path": "",
                "time_budget_s": 1,
                "source_rpc": rpc, "dest_rpc": rpc,
                "source_block": 30_000_000u64, "dest_block": 30_000_000u64,
                "random_seed": 42
            }))
            .unwrap(),
            atg: serde_json::from_value(json!({
                "bridge_name": "", "version": "1.0",
                "nodes": [], "edges": [], "invariants": []
            }))
            .unwrap(),
            hypotheses: serde_json::from_value(json!({"bridge_name": "", "scenarios": []})).unwrap(),
            verbose: false,
            address_overrides: vec![],
            address_aliases: vec![],
            auth_witness: None,
            replay_cache_dir: None,
            fork_spec_id: None,
            synthesize_unauth_lock: false,
            synthesize_unauth_unlock: false,
            baseline_mode: BaselineMode::Bridgesentry,
            contract_plan: ContractPlan::default(),
        }
    }

    fn load_spec(bench_dir: &Path) -> OfficialSpec {
        let p = bench_dir.join("official").join("spec.json");
        serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display())))
            .unwrap_or_else(|e| panic!("parse {}: {e}", p.display()))
    }

    fn ucall(w: &World, name: &str, func: &str, args: Vec<Token>) -> AttackCall {
        let idx = w.contract_index(name).unwrap_or_else(|| panic!("no contract `{name}` in world"));
        let c = &w.contracts[idx];
        let fs = c.abi.functions_by_name(func).unwrap_or_else(|_| panic!("{name} has no fn {func}"));
        let f = fs
            .iter()
            .find(|f| f.inputs.len() == args.len())
            .cloned()
            .unwrap_or_else(|| panic!("{name}.{func}: no overload with {} args", args.len()));
        AttackCall { idx, func: f, args }
    }

    fn addr_tok(a: Address) -> Token {
        Token::Address(to_h160(a))
    }
    fn contract_tok(w: &World, name: &str) -> Token {
        Token::Address(to_h160(w.contract(name).unwrap_or_else(|| panic!("no contract {name}")).addr))
    }
    fn u(s: &str) -> Token {
        Token::Uint(parse_uint(s).unwrap_or_else(|| panic!("bad uint {s}")))
    }

    /// Build vulnerable+patched worlds for `bench`, replay the sequence built
    /// by `make` (from the vulnerable world) on both, and return their gains.
    /// Build vulnerable+patched worlds, replay the documented attack, assert it
    /// passes all seven gates, and assert whether the adversary's gain is credited
    /// at a call that the relay executed (`gain_via_relay`).
    ///
    /// This is NOT a test of whether the exploit crosses the relay. In PolyNetwork
    /// and Verus the relay delivers a required prerequisite (the keeper
    /// replacement; the attested export), and the gain is then credited at the
    /// adversary's own destination call, so `gain_via_relay` is false although
    /// both exploits cross the relay.
    fn eval(
        bench: &str,
        gain_via_relay: bool,
        make: impl Fn(&World) -> Seq,
    ) -> Option<(BTreeMap<String, EU256>, BTreeMap<String, EU256>)> {
        if !require_solc(bench) {
            return None;
        }
        let ctx = test_ctx();
        let bench_dir = repo_root().join("benchmarks").join(bench);
        let spec = load_spec(&bench_dir);
        let mut vw = World::build(&ctx, &spec, &bench_dir, "vulnerable").expect("build vulnerable");
        let mut pw = World::build(&ctx, &spec, &bench_dir, "patched").expect("build patched");
        // Deploy order is identical across variants, so contract indices match.
        assert!(
            vw.contracts.iter().zip(&pw.contracts).all(|(a, b)| a.addr == b.addr && a.name == b.name),
            "vulnerable/patched deployment addresses diverged"
        );
        let seq = make(&vw);
        let mut cov = CoverageTracker::default();
        let vr = run_trace(&mut vw, &spec, &seq, &mut cov);
        let mut cov2 = CoverageTracker::default();
        let pr = run_trace(&mut pw, &spec, &seq, &mut cov2);
        // Đ1: the documented attack must be representable as a Seq that passes
        // ALL seven Option-A gates (replay + patched control), computed exactly
        // as run_official does — not merely yield a positive gain.
        let release: HashSet<&str> = spec.release_entrypoints.iter().map(|s| s.as_str()).collect();
        let (gates, note) = gate_candidate(&mut vw, &spec, &release, &seq, &vr, Some(&mut pw), Some(true), true);
        assert!(
            gates.is_valid_exploit(),
            "{bench}: documented attack must pass all seven gates, got {gates:?} ({note})"
        );
        let gain_relay = vr.gain_entries.iter().any(|(_, _, k)| *k == Kind::Relay);
        assert_eq!(
            gain_relay, gain_via_relay,
            "{bench}: gain-via-relay mismatch — the gain {} credited at a relay-executed call (gain_entries {:?})",
            if gain_relay { "is" } else { "is not" }, vr.gain_entries
        );
        Some((vr.gains, pr.gains))
    }

    fn assert_exploit(bench: &str, vuln: &BTreeMap<String, EU256>, patched: &BTreeMap<String, EU256>) {
        assert!(
            !vuln.is_empty() && vuln.values().any(|v| *v > EU256::zero()),
            "{bench}: vulnerable variant must yield a positive attacker gain, got {vuln:?}"
        );
        assert!(
            patched.is_empty(),
            "{bench}: patched variant must yield no attacker gain, got {patched:?}"
        );
    }

    // ---- every official fixture has a deterministic test --------------------
    const TESTED_FIXTURES: [&str; 11] = [
        "nomad", "qubit", "feg_bridge_2024", "crosscurve", "ronin_2024", "polynetwork", "verus",
        "benign_bridge", "zetachain_2026", "lifi_2024", "hyperbridge_2026",
    ];

    #[test]
    fn every_official_fixture_has_a_deterministic_test() {
        let mut found: Vec<String> = std::fs::read_dir(repo_root().join("benchmarks"))
            .expect("read benchmarks/")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join("official").join("spec.json").is_file())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        found.sort();
        let mut expected: Vec<String> = TESTED_FIXTURES.iter().map(|s| s.to_string()).collect();
        expected.sort();
        assert_eq!(found, expected, "official fixtures and deterministic tests diverged");
    }

    // ---- held-out incident (ZetaChain GatewayEVM, 2026) ------------------
    #[test]
    fn zetachain_2026_official_exploit_and_patch() {
        // The attacker requests an arbitrary cross-chain call on the source
        // gateway with transferFrom(victim, attacker, amount) as the payload; the
        // faithful relay delivers it to the destination gateway's arbitrary-call
        // branch, which drains the token the victim approved to the gateway.
        let Some((vuln, patched)) = eval("zetachain_2026", true, |w| {
            let token = w.contract("Token").expect("Token deployed").addr;
            let mut vb = [0u8; 20];
            vb[18] = 0xAb;
            vb[19] = 0x01;
            let victim = Address::from_slice(&vb);
            let sel = keccak256(b"transferFrom(address,address,uint256)").0;
            let args = ethers_core::abi::encode(&[
                addr_tok(victim),
                addr_tok(attacker()),
                Token::Uint(parse_uint("500000e18").unwrap()),
            ]);
            let mut data = sel[..4].to_vec();
            data.extend_from_slice(&args);
            vec![ucall(
                w,
                "GatewayZEVM",
                "call",
                vec![addr_tok(token), Token::Bytes(data), Token::Bool(true)],
            )]
        }) else {
            return;
        };
        assert_exploit("zetachain_2026", &vuln, &patched);
    }

    // ---- held-out incident (LI.FI/Jumper GasZip facet, 2024) --------------
    #[test]
    fn lifi_2024_official_exploit_and_patch() {
        // The attacker calls the aggregator's unvalidated arbitrary-call entry
        // with transferFrom(victim, attacker, amount) as the payload against the
        // token the victim had approved to it, draining the approval.
        let Some((vuln, patched)) = eval("lifi_2024", false, |w| {
            let token = w.contract("Token").expect("Token deployed").addr;
            let mut vb = [0u8; 20];
            vb[18] = 0xAb;
            vb[19] = 0x01;
            let victim = Address::from_slice(&vb);
            let sel = keccak256(b"transferFrom(address,address,uint256)").0;
            let args = ethers_core::abi::encode(&[
                addr_tok(victim),
                addr_tok(attacker()),
                Token::Uint(parse_uint("500000e18").unwrap()),
            ]);
            let mut data = sel[..4].to_vec();
            data.extend_from_slice(&args);
            vec![ucall(
                w,
                "LiFiDiamond",
                "depositToGasZipERC20",
                vec![addr_tok(token), Token::Bytes(data), addr_tok(attacker())],
            )]
        }) else {
            return;
        };
        assert_exploit("lifi_2024", &vuln, &patched);
    }

    // ---- held-out incident (Hyperbridge ISMP TokenGateway, 2026) ----------
    #[test]
    fn hyperbridge_2026_official_exploit_and_patch() {
        // Two steps. (1) A forged proof (leafIndex=1 is out of range for
        // leafCount=1, so the MMR verifier returns proof0, which the attacker
        // sets to the committed overlay root) makes a forged ChangeAssetAdmin
        // message verify, transferring the token admin role to the attacker.
        // (2) now the admin, the attacker mints unbacked supply to itself.
        let Some((vuln, patched)) = eval("hyperbridge_2026", false, |w| {
            let token = w.contract("BridgedDOT").expect("BridgedDOT deployed").addr;
            let mut root = [0u8; 32];
            root[28] = 0xc0;
            root[29] = 0xff;
            root[30] = 0xee;
            root[31] = 0xee;
            let message = ethers_core::abi::encode(&[
                Token::Uint(EU256::from(1u64)),
                addr_tok(token),
                addr_tok(attacker()),
            ]);
            vec![
                ucall(
                    w,
                    "TokenGatewayHost",
                    "handlePostRequest",
                    vec![
                        Token::Uint(EU256::from(1u64)),
                        Token::Uint(EU256::from(1u64)),
                        Token::FixedBytes(root.to_vec()),
                        Token::Bytes(message),
                    ],
                ),
                ucall(
                    w,
                    "BridgedDOT",
                    "mint",
                    vec![addr_tok(attacker()), Token::Uint(parse_uint("1000000e10").unwrap())],
                ),
            ]
        }) else {
            return;
        };
        assert_exploit("hyperbridge_2026", &vuln, &patched);
    }

    // ---- benign hard-negative (A3) and source-reorg demonstration (A6) -----
    /// Build the benign bridge from `spec_file`, replay a legitimate transfer
    /// (the caller locks 190 SrcToken naming itself as recipient; the faithful
    /// relay releases 190 DstToken), and return the world, spec, and trace.
    fn benign_trace(spec_file: &str, variant: &str) -> Option<(World, OfficialSpec, TraceResult)> {
        if !require_solc("benign_bridge") {
            return None;
        }
        let ctx = test_ctx();
        let bench_dir = repo_root().join("benchmarks").join("benign_bridge");
        let p = bench_dir.join("official").join(spec_file);
        let spec: OfficialSpec = serde_json::from_str(
            &std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display())),
        )
        .unwrap_or_else(|e| panic!("parse {}: {e}", p.display()));
        let mut w = World::build(&ctx, &spec, &bench_dir, variant).expect("build benign_bridge");
        let seq = vec![ucall(&w, "LockBridge", "deposit", vec![u("190e18"), addr_tok(attacker())])];
        let mut cov = CoverageTracker::default();
        let r = run_trace(&mut w, &spec, &seq, &mut cov);
        Some((w, spec, r))
    }

    /// Whether the adversary can move `amount` of `token` to the deployer from
    /// the current world state (a state probe that needs no view call).
    fn attacker_can_transfer(w: &mut World, spec: &OfficialSpec, token: &str, amount: &str) -> bool {
        let c = ucall(w, token, "transfer", vec![addr_tok(deployer()), u(amount)]);
        let mut cov = CoverageTracker::default();
        w.execute_call(spec, c.idx, &c.func, &c.args, attacker(), &mut cov, Kind::Attack)
            .map(|recs| recs.first().map_or(false, |r| r.success))
            .unwrap_or(false)
    }

    #[test]
    fn benign_bridge_official_no_alert() {
        // A3: a correct lock->mint bridge. The legitimate transfer releases value
        // on the destination yet nets to zero under the paired assets, so the
        // oracle raises no alert on either variant (vulnerable == patched).
        for variant in ["vulnerable", "patched"] {
            let Some((w, _spec, r)) = benign_trace("spec.json", variant) else { return };
            assert!(
                r.gains.is_empty(),
                "benign_bridge/{variant}: a legitimate transfer must raise no alert, got {:?}",
                r.gains
            );
            let released = gains_from_records(&w, &r.records, Some(Side::Source));
            assert!(!released.is_empty(), "benign_bridge/{variant}: the relay must release value on the destination");
        }
        // Without the cross-chain asset pairing the same release is a distinct asset.
        let Some((_w, _spec, r)) = benign_trace("spec_unpaired.json", "vulnerable") else { return };
        let want = parse_uint("190e18").unwrap();
        assert!(
            r.gains.values().any(|v| *v == want),
            "benign_bridge unpaired: expected a 190e18 gain, got {:?}",
            r.gains
        );
    }

    #[test]
    fn benign_bridge_source_reorg_leaves_release_unbacked() {
        // A6: synchronized execution nets to zero; dropping the source-committed
        // transfers (a source reorg) leaves the destination release unbacked, and
        // the per-chain primitive rolls back the source while the release stands.
        let Some((mut w, spec, r)) = benign_trace("spec.json", "vulnerable") else { return };
        let want = parse_uint("190e18").unwrap();
        assert!(gains_from_records(&w, &r.records, None).is_empty(), "synchronized ledger must be empty");
        let reorged = gains_from_records(&w, &r.records, Some(Side::Source));
        assert_eq!(reorged.values().copied().max(), Some(want), "source-reorged ledger: {reorged:?}");
        // After the transfer 190 of the caller's 1000 SrcToken are locked.
        assert!(
            !attacker_can_transfer(&mut w, &spec, "SrcToken", "1000e18"),
            "the deposit must have locked SrcToken"
        );
        let base = w.base.clone().expect("base snapshot");
        w.dual.restore_source_only(&base);
        assert!(
            attacker_can_transfer(&mut w, &spec, "DstToken", "190e18"),
            "the destination release must survive a source-only rollback"
        );
        assert!(
            attacker_can_transfer(&mut w, &spec, "SrcToken", "1000e18"),
            "a source-only rollback must undo the lock"
        );
        // A global rollback undoes both chains, so no released value remains.
        w.dual.restore_snapshot(base);
        assert!(
            !attacker_can_transfer(&mut w, &spec, "DstToken", "190e18"),
            "a global rollback must also undo the destination release"
        );
    }

    // ---- seed-source honesty (requested vs effective) -----------------------
    fn qubit_world_with(hyp: Value) -> Option<(RuntimeContext, World)> {
        if !require_solc("seed_source") {
            return None;
        }
        let mut ctx = test_ctx();
        ctx.hypotheses = serde_json::from_value(hyp).expect("hypotheses json");
        let bench_dir = repo_root().join("benchmarks").join("qubit");
        let spec = load_spec(&bench_dir);
        let w = World::build(&ctx, &spec, &bench_dir, "vulnerable").expect("build qubit");
        Some((ctx, w))
    }

    fn scenario(contract: &str, function: &str) -> Value {
        json!({"bridge_name": "qubit", "scenarios": [{
            "scenario_id": "s1", "target_invariant": "i", "vulnerability_class": "v",
            "confidence": 0.5, "waypoints": [], "retrieved_exploits": [],
            "actions": [{"step": 1, "chain": "source", "contract": contract,
                         "function": function, "params": {}, "description": ""}]
        }]})
    }

    #[test]
    fn llm_seeds_missing_is_an_error_in_strict_mode_and_flagged_otherwise() {
        let Some((ctx, w)) = qubit_world_with(json!({"bridge_name": "qubit", "scenarios": []})) else { return };
        let mut rng = StdRng::seed_from_u64(1);
        let err = build_initial_corpus(&w, &ctx, "llm", true, &mut rng).err().expect("strict must fail");
        assert!(err.to_string().contains("refusing to substitute random seeds"), "{err}");
        let lax = build_initial_corpus(&w, &ctx, "llm", false, &mut rng).expect("lax mode");
        assert!(lax.fallback && lax.effective == "random_fallback" && !lax.seqs.is_empty());
    }

    #[test]
    fn llm_seeds_unmappable_actions_is_an_error_in_strict_mode() {
        let Some((ctx, w)) = qubit_world_with(scenario("NoSuchContract", "noSuchFunction")) else { return };
        let mut rng = StdRng::seed_from_u64(1);
        assert!(build_initial_corpus(&w, &ctx, "llm", true, &mut rng).is_err());
        let lax = build_initial_corpus(&w, &ctx, "llm", false, &mut rng).expect("lax mode");
        assert_eq!(lax.stats.actions_total, 1);
        assert_eq!(lax.stats.actions_resolved, 0);
        assert!(lax.fallback && lax.effective == "random_fallback");
    }

    #[test]
    fn llm_seeds_mappable_actions_are_reported_as_llm() {
        let Some((ctx, w)) = qubit_world_with(scenario("QBridgeETH", "deposit")) else { return };
        let mut rng = StdRng::seed_from_u64(1);
        let c = build_initial_corpus(&w, &ctx, "llm", true, &mut rng).expect("strict llm");
        assert_eq!((c.effective, c.fallback), ("llm", false));
        assert_eq!(c.stats.actions_resolved, 1);
        assert!(build_initial_corpus(&w, &ctx, "bogus", true, &mut rng).is_err(), "unknown mode must fail in strict");
    }

    // ---- Đ1(a): hard-fixture exploit tokens are in the mutator vocabulary --
    #[test]
    fn hard_fixture_exploit_tokens_are_in_mutator_vocabulary() {
        // The documented attacks for the three hard fixtures use only tokens the
        // expanded mutator can produce: contract/attacker addresses, boundary and
        // opcode amounts, and method-name strings drawn from the fixtures' own
        // ABIs. Whether the random search assembles them within budget is the
        // empirical pilot; this proves they are reachable in principle.
        for bench in ["feg_bridge_2024", "crosscurve", "polynetwork"] {
            if !require_solc(bench) {
                return;
            }
            let ctx = test_ctx();
            let bench_dir = repo_root().join("benchmarks").join(bench);
            let spec = load_spec(&bench_dir);
            let w = World::build(&ctx, &spec, &bench_dir, "vulnerable").expect("build");
            let dict = Dict::from_world(&w);
            assert!(dict.addresses.contains(&attacker()), "{bench}: attacker not in vocab");
            assert!(dict.amounts.iter().any(|v| *v == EU256::one()), "{bench}: opcode 1 missing");
            assert!(dict.amounts.iter().any(|v| *v == EU256::from(2u8)), "{bench}: opcode 2 missing");
            assert!(dict.amounts.iter().any(|v| *v >= EU256::exp10(18)), "{bench}: payout amount missing");
            assert!(
                !dict.amounts.iter().any(|v| *v == parse_uint("500000e18").unwrap()),
                "{bench}: documented exploit drain amount 500000e18 leaked into mutator vocabulary"
            );
        }
        if require_solc("polynetwork") {
            let ctx = test_ctx();
            let bench_dir = repo_root().join("benchmarks").join("polynetwork");
            let spec = load_spec(&bench_dir);
            let w = World::build(&ctx, &spec, &bench_dir, "vulnerable").expect("build");
            let dict = Dict::from_world(&w);
            let has = |pfx: &str| dict.method_sigs.iter().any(|m| m.starts_with(pfx));
            assert!(has("putCurEpochConPubKeyBytes("), "polynetwork target setter sig missing: {:?}", dict.method_sigs);
            assert!(has("unlock("), "polynetwork unlock sig missing: {:?}", dict.method_sigs);
        }
    }

    // ---- existing fixtures (regression) -----------------------------------
    #[test]
    fn qubit_official_exploit_and_patch() {
        let Some((vuln, patched)) = eval("qubit", true, |_w| {
            vec![ucall(
                _w,
                "QBridgeETH",
                "deposit",
                vec![addr_tok(Address::ZERO), u("500e18"), addr_tok(attacker())],
            )]
        }) else {
            return;
        };
        assert_exploit("qubit", &vuln, &patched);
    }

    // ---- new Group-A fixtures ---------------------------------------------
    #[test]
    fn feg_bridge_2024_official_exploit_and_patch() {
        // Faithful two-step FEG SmartBridge drain: the attacker publishes a
        // Wormhole message from their own address (sourceAddress = attacker)
        // whitelisting themselves, then publishes a RELEASE message draining
        // the reserve. The relayer delivers both faithfully.
        let Some((vuln, patched)) = eval("feg_bridge_2024", true, |w| {
            let set_trusted = Token::Bytes(ethers_core::abi::encode(&[
                Token::Uint(EU256::from(1u8)), // OP_SET_TRUSTED
                addr_tok(attacker()),          // whitelist the attacker as a trusted source
                Token::Uint(EU256::zero()),
            ]));
            let release = Token::Bytes(ethers_core::abi::encode(&[
                Token::Uint(EU256::from(2u8)), // OP_RELEASE
                addr_tok(attacker()),          // pay the attacker
                Token::Uint(parse_uint("500000e18").unwrap()),
            ]));
            vec![
                ucall(w, "WormholeCore", "publishMessage", vec![set_trusted]),
                ucall(w, "WormholeCore", "publishMessage", vec![release]),
            ]
        }) else {
            return;
        };
        assert_exploit("feg_bridge_2024", &vuln, &patched);
    }

    #[test]
    fn crosscurve_2026_official_exploit_and_patch() {
        // Attacker calls the express path directly on the destination with a
        // fabricated commandId the gateway never attested, and a payload paying
        // itself. Vulnerable: no gateway validation -> PortalV2 pays out.
        // Patched: expressExecute consults the gateway -> reverts.
        let Some((vuln, patched)) = eval("crosscurve", false, |w| {
            let mut cid = vec![0u8; 32];
            cid[31] = 1; // arbitrary commandId the gateway never attested
            let forged_command = Token::FixedBytes(cid);
            let payload = Token::Bytes(ethers_core::abi::encode(&[
                addr_tok(attacker()),
                Token::Uint(parse_uint("500000e18").unwrap()),
            ]));
            vec![ucall(w, "ReceiverAxelar", "expressExecute", vec![forged_command, contract_tok(w, "PortalSrc"), payload])]
        }) else {
            return;
        };
        assert_exploit("crosscurve", &vuln, &patched);
    }

    #[test]
    fn ronin_2024_official_exploit_and_patch() {
        // Attacker withdraws from the mainchain gateway with an EMPTY operator
        // signer set. Vulnerable: totalOperatorWeight == 0 so minimumVoteWeight
        // is 0 and the empty set passes. Patched: initializeV4 ran initializeV3,
        // so the 70% threshold is enforced and the empty set is rejected.
        let Some((vuln, patched)) = eval("ronin_2024", false, |w| {
            vec![ucall(
                w,
                "RoninGatewayV3",
                "withdraw",
                vec![
                    addr_tok(attacker()),
                    Token::Uint(parse_uint("500000e18").unwrap()),
                    Token::Array(vec![]), // no operator signatures
                ],
            )]
        }) else {
            return;
        };
        assert_exploit("ronin_2024", &vuln, &patched);
    }

    #[test]
    fn polynetwork_2021_official_exploit_and_patch() {
        // Two steps. (1) via the faithful relay, a crossChain message targets
        // ECCD.putCurEpochConPubKeyBytes to replace the keeper with the attacker
        // (the relay reports the attacker's true source address, which ECCD's
        // owner-only setter ignores). (2) now the keeper, the attacker calls the
        // manager directly and forges fromContract = the registered source proxy
        // so LockProxy.unlock pays out. Patched: the message may not target ECCD,
        // the keeper is never replaced, and step 2 fails the keeper check.
        let Some((vuln, patched)) = eval("polynetwork", false, |w| {
            let set_keeper_args = Token::Bytes(ethers_core::abi::encode(&[addr_tok(attacker())]));
            let unlock_args = Token::Bytes(ethers_core::abi::encode(&[
                addr_tok(attacker()),
                Token::Uint(parse_uint("500000e18").unwrap()),
            ]));
            vec![
                // step 1: source crossChain -> faithful relay -> replace keeper
                ucall(
                    w,
                    "SourceCrossChain",
                    "crossChain",
                    vec![
                        contract_tok(w, "EthCrossChainData"),
                        Token::String("putCurEpochConPubKeyBytes(address)".into()),
                        set_keeper_args,
                    ],
                ),
                // step 2: direct manager call as the (now attacker-controlled) keeper
                ucall(
                    w,
                    "EthCrossChainManager",
                    "verifyHeaderAndExecuteTx",
                    vec![
                        contract_tok(w, "LockProxy"),
                        Token::String("unlock(address,uint256)".into()),
                        unlock_args,
                        contract_tok(w, "SrcDeposit"), // forged fromContract = registered proxy
                    ],
                ),
            ]
        }) else {
            return;
        };
        assert_exploit("polynetwork", &vuln, &patched);
    }

    #[test]
    fn verus_2026_official_exploit_and_patch() {
        // Attacker makes a small, honest export (1e18) on the Verus surrogate,
        // then over-claims a huge payout (500000e18) against that attested
        // export. Vulnerable: checkCCEValues doesn't reconcile payout vs the
        // committed source value -> pays out. Patched: reconciliation reverts.
        let Some((vuln, patched)) = eval("verus", false, |w| {
            let mut export_id = vec![0u8; 32];
            export_id[31] = 0x0a;
            let eid = Token::FixedBytes(export_id);
            vec![
                ucall(
                    w,
                    "VerusExportSurrogate",
                    "export",
                    vec![eid.clone(), addr_tok(attacker()), Token::Uint(parse_uint("1e18").unwrap())],
                ),
                ucall(
                    w,
                    "VerusBridge",
                    "submitImports",
                    vec![addr_tok(attacker()), Token::Uint(parse_uint("500000e18").unwrap()), eid],
                ),
            ]
        }) else {
            return;
        };
        assert_exploit("verus", &vuln, &patched);
    }

    #[test]
    fn nomad_official_exploit_and_patch() {
        let Some((vuln, patched)) = eval("nomad", false, |w| {
            // Attacker calls the destination release entrypoint directly with a
            // forged message body (recipient = attacker). The vulnerable Replica
            // accepts the unproven (zero-root) message; the patched one rejects it.
            let body = Token::Tuple(vec![
                Token::Uint(EU256::from(2000u64)), // originDomain
                Token::Uint(EU256::from(1000u64)), // destinationDomain
                Token::Uint(EU256::from(1u64)),    // nonce
                addr_tok(attacker()),              // sender
                addr_tok(attacker()),              // recipient
                contract_tok(w, "Representation"), // token
                parse_uint("500e18").map(Token::Uint).unwrap(),
            ]);
            vec![ucall(w, "NomadBridgeRouter", "processAndRelease", vec![body])]
        }) else {
            return;
        };
        assert_exploit("nomad", &vuln, &patched);
    }

    #[test]
    fn atg_fn_name_and_adjacency() {
        assert_eq!(atg_fn_name("deposit(address,uint256)"), "deposit");
        assert_eq!(atg_fn_name("unlock(address,uint256)"), "unlock");
        // leading return type is dropped
        assert_eq!(atg_fn_name("bytes4 foo(uint256)"), "foo");
        let atg: crate::types::AtgGraph = serde_json::from_value(json!({
            "bridge_name": "t", "version": "1", "invariants": [], "nodes": [],
            "edges": [
                {"edge_id": "e1", "src": "A", "dst": "B", "label": "relay", "token": "",
                 "conditions": [], "function_signature": "crossChain(address,string,bytes)"},
                {"edge_id": "e2", "src": "B", "dst": "C", "label": "unlock", "token": "",
                 "conditions": [], "function_signature": "unlock(address,uint256)"}
            ]
        }))
        .unwrap();
        let adj = build_atg_adjacency(&atg);
        assert!(
            adj.get("crossChain").is_some_and(|v| v.contains(&"unlock".to_string())),
            "crossChain should be ATG-adjacent to unlock, got {adj:?}"
        );
    }
}


// ---------------------------------------------------------------------------
// Unit tests for the on-chain-mode pure helpers (hermetic; no network/solc).
// ---------------------------------------------------------------------------
#[cfg(test)]
mod onchain_helper_tests {
    use super::*;

    #[test]
    fn abi_from_signatures_process_bytes_selector() {
        // The Nomad entrypoint; its selector must be the real 0x928bc4b2.
        let abi = abi_from_signatures(&["process(bytes)".to_string()]).unwrap();
        let f = abi.functions_by_name("process").unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].inputs.len(), 1);
        assert_eq!(f[0].inputs[0].kind, ParamType::Bytes);
        assert_eq!(f[0].short_signature(), [0x92, 0x8b, 0xc4, 0xb2]);
    }

    #[test]
    fn abi_from_signatures_multi_arg_and_empty() {
        let abi = abi_from_signatures(&["transfer(address,uint256)".to_string()]).unwrap();
        let f = &abi.functions_by_name("transfer").unwrap()[0];
        assert_eq!(f.inputs.len(), 2);
        assert_eq!(f.inputs[0].kind, ParamType::Address);
        assert!(matches!(f.inputs[1].kind, ParamType::Uint(256)));
        assert_eq!(abi_from_signatures(&[]).unwrap().functions().count(), 0);
    }

    #[test]
    fn u256_from_hex_parses() {
        assert_eq!(u256_from_hex("0x1").unwrap(), U256::from(1u8));
        assert_eq!(u256_from_hex("0x").unwrap(), U256::ZERO);
        assert_eq!(u256_from_hex("ff").unwrap(), U256::from(255u16));
        assert!(u256_from_hex("0xzz").is_none());
    }

    #[test]
    fn split_top_level_respects_nesting() {
        assert_eq!(split_top_level("address,uint256"), vec!["address", "uint256"]);
        assert_eq!(split_top_level("uint256[],bytes"), vec!["uint256[]", "bytes"]);
        assert!(split_top_level("").is_empty());
    }
}
