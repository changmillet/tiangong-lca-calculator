//! Local foreground OAT tornado, multi-distribution Monte Carlo, shared variable DAG,
//! and Common Random Numbers (CRN) paired scenario comparison with zero per-draw JSON serialization.
use super::{
    analysis_advanced::rng::Drbg,
    compile::{self, VerifiedMethods},
    contracts::{Bounds, DatasetRef, MethodAxis, NormalizedModel},
    local::{self, ModelInput},
};
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Instant,
};

pub const INPUT_SCHEMA: &str = "lca.model-local-analysis.v1";
pub const RESULT_SCHEMA: &str = "lca.model-local-analysis-result.v1";
pub const GENERATOR: &str = "hmac-drbg-sha256-sp800-90a-v1";
pub const MIN_SAMPLE_COUNT: usize = 2;
pub const MAX_SAMPLE_COUNT: usize = 100_000;
const MAX_VARIABLES: usize = 4096;
const MAX_SCENARIOS: usize = 64;
const MAX_PAIRS: usize = 256;
const MAX_EXPR_LEN: usize = 1024;
const MAX_EXPR_DEPTH: usize = 64;
const MAX_NORMAL_REJECTIONS: usize = 128;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LocalAnalysisMode {
    Oat,
    MonteCarlo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum LocalDistribution {
    Fixed {
        value: f64,
    },
    Uniform {
        min: f64,
        max: f64,
    },
    Triangular {
        min: f64,
        mode: f64,
        max: f64,
    },
    Normal {
        mean: f64,
        sd: f64,
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
    },
    LogNormal {
        median: f64,
        sigma: f64,
    },
    BetaPert {
        min: f64,
        mode: f64,
        max: f64,
        #[serde(default)]
        lambda: Option<f64>,
    },
    DiscreteEmpirical {
        values: Vec<f64>,
    },
    Derived {
        expr: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalVariable {
    pub name: String,
    #[serde(default)]
    pub baseline: Option<f64>,
    pub distribution: LocalDistribution,
    #[serde(default)]
    pub oat_low: Option<f64>,
    #[serde(default)]
    pub oat_high: Option<f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum BindingTarget {
    #[default]
    Exchange,
    FunctionalAmount,
}

fn unit_scale() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExchangeBinding {
    #[serde(default)]
    pub target: BindingTarget,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub exchange_id: Option<String>,
    pub variable_name: String,
    #[serde(default = "unit_scale")]
    pub scale: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalAnalysisScenario {
    pub id: String,
    pub model_input: ModelInput,
    #[serde(default)]
    pub bindings: Vec<ExchangeBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScenarioPair {
    pub id: String,
    pub base_scenario_id: String,
    pub compare_scenario_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalAnalysisInput {
    pub schema_version: String,
    pub mode: LocalAnalysisMode,
    #[serde(default)]
    pub seed_hex: Option<String>,
    #[serde(default)]
    pub sample_count: Option<usize>,
    pub variables: Vec<LocalVariable>,
    pub scenarios: Vec<LocalAnalysisScenario>,
    #[serde(default)]
    pub pairs: Vec<ScenarioPair>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuantileSummary {
    #[serde(rename = "p2_5")]
    pub p2_5: f64,
    pub p5: f64,
    pub p50: f64,
    pub p95: f64,
    #[serde(rename = "p97_5")]
    pub p97_5: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OatVariableMethodResult {
    pub variable_name: String,
    pub method_id: String,
    pub method_version: String,
    pub unit: String,
    pub variable_baseline: f64,
    pub variable_low: f64,
    pub variable_high: f64,
    pub baseline: f64,
    pub low_value: f64,
    pub high_value: f64,
    pub low_delta: f64,
    pub high_delta: f64,
    pub swing: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MethodSummaryStats {
    pub method_id: String,
    pub method_version: String,
    pub unit: String,
    pub sample_count: usize,
    pub mean: f64,
    pub sd: f64,
    pub mcse: f64,
    pub min: f64,
    pub max: f64,
    pub quantiles: QuantileSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpearmanCorrelation {
    pub variable_name: String,
    pub method_id: String,
    pub method_version: String,
    pub rho: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioAnalysisResult {
    pub id: String,
    pub methods: Vec<MethodAxis>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oat: Vec<OatVariableMethodResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub monte_carlo: Vec<MethodSummaryStats>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spearman: Vec<SpearmanCorrelation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PairedMethodStats {
    pub method_id: String,
    pub method_version: String,
    pub unit: String,
    pub sample_count: usize,
    pub mean: f64,
    pub sd: f64,
    pub mcse: f64,
    pub min: f64,
    pub max: f64,
    pub quantiles: QuantileSummary,
    pub prob_compare_less_than_base: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PairedScenarioResult {
    pub id: String,
    pub base_scenario_id: String,
    pub compare_scenario_id: String,
    pub methods: Vec<PairedMethodStats>,
    pub spearman: Vec<SpearmanCorrelation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalAnalysisResult {
    pub schema_version: String,
    pub mode: LocalAnalysisMode,
    pub engine: String,
    pub engine_version: String,
    pub profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_count: Option<usize>,
    pub elapsed_millis: u64,
    pub scenarios: Vec<ScenarioAnalysisResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<PairedScenarioResult>,
}

// --- Expression AST and parser for Derived variables ---

#[derive(Debug, Clone)]
enum Expr {
    Number(f64),
    Var(usize),
    Neg(Box<Expr>),
    Add(Box<Expr>, Box<Expr>),
    Sub(Box<Expr>, Box<Expr>),
    Mul(Box<Expr>, Box<Expr>),
    Div(Box<Expr>, Box<Expr>),
}

impl Expr {
    fn eval(&self, values: &[f64]) -> anyhow::Result<f64> {
        let out = match self {
            Self::Number(v) => *v,
            Self::Var(idx) => values[*idx],
            Self::Neg(inner) => -inner.eval(values)?,
            Self::Add(a, b) => a.eval(values)? + b.eval(values)?,
            Self::Sub(a, b) => a.eval(values)? - b.eval(values)?,
            Self::Mul(a, b) => a.eval(values)? * b.eval(values)?,
            Self::Div(a, b) => {
                let denom = b.eval(values)?;
                ensure!(denom != 0.0, "local_analysis_expr_divide_by_zero");
                a.eval(values)? / denom
            }
        };
        ensure!(out.is_finite(), "local_analysis_expr_nonfinite");
        Ok(if out == 0.0 { 0.0 } else { out })
    }
}

struct ExprParser<'a> {
    src: &'a [u8],
    pos: usize,
    names: &'a HashMap<String, usize>,
    deps: BTreeSet<usize>,
}

impl<'a> ExprParser<'a> {
    fn parse(
        text: &'a str,
        names: &'a HashMap<String, usize>,
    ) -> anyhow::Result<(Expr, BTreeSet<usize>)> {
        ensure!(
            !text.trim().is_empty() && text.len() <= MAX_EXPR_LEN,
            "local_analysis_expr_syntax"
        );
        let mut parser = Self {
            src: text.as_bytes(),
            pos: 0,
            names,
            deps: BTreeSet::new(),
        };
        let expr = parser.parse_add(0)?;
        parser.skip_ws();
        ensure!(parser.pos == parser.src.len(), "local_analysis_expr_syntax");
        Ok((expr, parser.deps))
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }

    fn parse_add(&mut self, depth: usize) -> anyhow::Result<Expr> {
        ensure!(depth < MAX_EXPR_DEPTH, "local_analysis_expr_depth");
        let mut lhs = self.parse_mul(depth + 1)?;
        while let Some(op @ (b'+' | b'-')) = self.peek() {
            self.pos += 1;
            let rhs = self.parse_mul(depth + 1)?;
            lhs = if op == b'+' {
                Expr::Add(Box::new(lhs), Box::new(rhs))
            } else {
                Expr::Sub(Box::new(lhs), Box::new(rhs))
            };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self, depth: usize) -> anyhow::Result<Expr> {
        ensure!(depth < MAX_EXPR_DEPTH, "local_analysis_expr_depth");
        let mut lhs = self.parse_unary(depth + 1)?;
        while let Some(op @ (b'*' | b'/')) = self.peek() {
            self.pos += 1;
            let rhs = self.parse_unary(depth + 1)?;
            lhs = if op == b'*' {
                Expr::Mul(Box::new(lhs), Box::new(rhs))
            } else {
                Expr::Div(Box::new(lhs), Box::new(rhs))
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self, depth: usize) -> anyhow::Result<Expr> {
        ensure!(depth < MAX_EXPR_DEPTH, "local_analysis_expr_depth");
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary(depth + 1)
            }
            Some(b'-') => {
                self.pos += 1;
                Ok(Expr::Neg(Box::new(self.parse_unary(depth + 1)?)))
            }
            _ => self.parse_primary(depth + 1),
        }
    }

    fn parse_primary(&mut self, depth: usize) -> anyhow::Result<Expr> {
        ensure!(depth < MAX_EXPR_DEPTH, "local_analysis_expr_depth");
        match self.peek() {
            Some(b'(') => {
                self.pos += 1;
                let expr = self.parse_add(depth + 1)?;
                ensure!(self.peek() == Some(b')'), "local_analysis_expr_syntax");
                self.pos += 1;
                Ok(expr)
            }
            Some(c) if c.is_ascii_digit() || c == b'.' => self.parse_number(),
            Some(c) if c.is_ascii_alphabetic() || c == b'_' => self.parse_ident(),
            _ => bail!("local_analysis_expr_syntax"),
        }
    }

    fn parse_number(&mut self) -> anyhow::Result<Expr> {
        let start = self.pos;
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos < self.src.len() && self.src[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if self.pos < self.src.len() && matches!(self.src[self.pos], b'e' | b'E') {
            self.pos += 1;
            if self.pos < self.src.len() && matches!(self.src[self.pos], b'+' | b'-') {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            ensure!(self.pos > exp_start, "local_analysis_expr_syntax");
        }
        let token = std::str::from_utf8(&self.src[start..self.pos])?;
        let val: f64 = token.parse().context("local_analysis_expr_syntax")?;
        ensure!(val.is_finite(), "local_analysis_expr_nonfinite");
        Ok(Expr::Number(val))
    }

    fn parse_ident(&mut self) -> anyhow::Result<Expr> {
        let start = self.pos;
        while self.pos < self.src.len()
            && (self.src[self.pos].is_ascii_alphanumeric() || self.src[self.pos] == b'_')
        {
            self.pos += 1;
        }
        let ident = std::str::from_utf8(&self.src[start..self.pos])?;
        let &idx = self
            .names
            .get(ident)
            .context("local_analysis_unknown_variable")?;
        self.deps.insert(idx);
        Ok(Expr::Var(idx))
    }
}

// --- Compiled variable DAG & sampling ---

#[derive(Debug)]
struct CompiledVariable {
    name: String,
    distribution: LocalDistribution,
    derived_expr: Option<Expr>,
    baseline: f64,
    oat_low: f64,
    oat_high: f64,
}

#[derive(Debug)]
struct CompiledDag {
    variables: Vec<CompiledVariable>,
    topo_order: Vec<usize>,
    name_to_idx: HashMap<String, usize>,
}

fn is_valid_ident(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && name.len() <= 128
}

fn validate_distribution(dist: &LocalDistribution) -> anyhow::Result<()> {
    match dist {
        LocalDistribution::Fixed { value } => {
            ensure!(value.is_finite(), "local_analysis_distribution_invalid");
        }
        LocalDistribution::Uniform { min, max } => {
            ensure!(
                min.is_finite() && max.is_finite() && min <= max && (max - min).is_finite(),
                "local_analysis_distribution_invalid"
            );
        }
        LocalDistribution::Triangular { min, mode, max } => {
            ensure!(
                min.is_finite()
                    && mode.is_finite()
                    && max.is_finite()
                    && min <= mode
                    && mode <= max
                    && (max - min).is_finite(),
                "local_analysis_distribution_invalid"
            );
        }
        LocalDistribution::Normal { mean, sd, min, max } => {
            ensure!(
                mean.is_finite() && sd.is_finite() && *sd >= 0.0,
                "local_analysis_distribution_invalid"
            );
            if let Some(lo) = min {
                ensure!(lo.is_finite(), "local_analysis_distribution_invalid");
            }
            if let Some(hi) = max {
                ensure!(hi.is_finite(), "local_analysis_distribution_invalid");
            }
            if let (Some(lo), Some(hi)) = (min, max) {
                ensure!(lo <= hi, "local_analysis_distribution_invalid");
            }
            if *sd == 0.0 {
                ensure!(
                    min.is_none_or(|lo| *mean >= lo) && max.is_none_or(|hi| *mean <= hi),
                    "local_analysis_distribution_invalid"
                );
            }
        }
        LocalDistribution::LogNormal { median, sigma } => {
            ensure!(
                median.is_finite() && sigma.is_finite() && *sigma >= 0.0,
                "local_analysis_distribution_invalid"
            );
            if *sigma > 0.0 {
                ensure!(*median > 0.0, "local_analysis_distribution_invalid");
            }
        }
        LocalDistribution::BetaPert {
            min,
            mode,
            max,
            lambda,
        } => {
            let lam = lambda.unwrap_or(4.0);
            ensure!(
                min.is_finite()
                    && mode.is_finite()
                    && max.is_finite()
                    && lam.is_finite()
                    && lam > 0.0
                    && min <= mode
                    && mode <= max
                    && (max - min).is_finite(),
                "local_analysis_distribution_invalid"
            );
        }
        LocalDistribution::DiscreteEmpirical { values } => {
            ensure!(
                !values.is_empty() && values.iter().all(|v| v.is_finite()),
                "local_analysis_distribution_invalid"
            );
        }
        LocalDistribution::Derived { expr } => {
            ensure!(!expr.trim().is_empty(), "local_analysis_expr_syntax");
        }
    }
    Ok(())
}

fn default_baseline(dist: &LocalDistribution) -> f64 {
    match dist {
        LocalDistribution::Fixed { value } => *value,
        LocalDistribution::Uniform { min, max } => min + 0.5 * (max - min),
        LocalDistribution::Triangular { mode, .. } | LocalDistribution::BetaPert { mode, .. } => {
            *mode
        }
        LocalDistribution::Normal { mean, .. } => *mean,
        LocalDistribution::LogNormal { median, .. } => *median,
        LocalDistribution::DiscreteEmpirical { values } => values[0],
        LocalDistribution::Derived { .. } => 0.0,
    }
}

fn default_oat_bounds(dist: &LocalDistribution, baseline: f64) -> (f64, f64) {
    match dist {
        LocalDistribution::Uniform { min, max }
        | LocalDistribution::Triangular { min, max, .. }
        | LocalDistribution::BetaPert { min, max, .. } => (*min, *max),
        LocalDistribution::Normal {
            min: Some(lo),
            max: Some(hi),
            ..
        } => (*lo, *hi),
        LocalDistribution::DiscreteEmpirical { values } => {
            let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
            let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            (lo, hi)
        }
        _ => {
            let span = 0.1 * baseline.abs();
            (baseline - span, baseline + span)
        }
    }
}

fn compile_dag(vars: &[LocalVariable]) -> anyhow::Result<CompiledDag> {
    ensure!(
        !vars.is_empty() && vars.len() <= MAX_VARIABLES,
        "local_analysis_variables_invalid"
    );
    let mut name_to_idx = HashMap::with_capacity(vars.len());
    for (idx, var) in vars.iter().enumerate() {
        ensure!(is_valid_ident(&var.name), "local_analysis_variable_name");
        ensure!(
            name_to_idx.insert(var.name.clone(), idx).is_none(),
            "local_analysis_duplicate_variable"
        );
        validate_distribution(&var.distribution)?;
    }

    let mut exprs: Vec<Option<Expr>> = vec![None; vars.len()];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); vars.len()];
    for (idx, var) in vars.iter().enumerate() {
        if let LocalDistribution::Derived { expr } = &var.distribution {
            let (parsed, deps) = ExprParser::parse(expr, &name_to_idx)?;
            exprs[idx] = Some(parsed);
            adj[idx] = deps.into_iter().collect();
        }
    }
    let topo_order = topological_sort(&adj)?;

    let mut compiled = Vec::with_capacity(vars.len());
    for (idx, var) in vars.iter().enumerate() {
        let base = match var.baseline {
            Some(v) => {
                ensure!(v.is_finite(), "local_analysis_baseline_invalid");
                v
            }
            None => default_baseline(&var.distribution),
        };
        let (def_lo, def_hi) = default_oat_bounds(&var.distribution, base);
        let oat_low = var.oat_low.unwrap_or(def_lo);
        let oat_high = var.oat_high.unwrap_or(def_hi);
        ensure!(
            oat_low.is_finite() && oat_high.is_finite() && oat_low <= oat_high,
            "local_analysis_oat_bounds_invalid"
        );
        compiled.push(CompiledVariable {
            name: var.name.clone(),
            distribution: var.distribution.clone(),
            derived_expr: exprs[idx].take(),
            baseline: base,
            oat_low,
            oat_high,
        });
    }

    // Reconcile Derived baselines in topological order.
    let mut baseline_vec = vec![0.0_f64; compiled.len()];
    for &idx in &topo_order {
        baseline_vec[idx] = match &compiled[idx].derived_expr {
            Some(expr) => expr.eval(&baseline_vec)?,
            None => compiled[idx].baseline,
        };
        compiled[idx].baseline = baseline_vec[idx];
    }

    Ok(CompiledDag {
        variables: compiled,
        topo_order,
        name_to_idx,
    })
}

fn topological_sort(deps: &[Vec<usize>]) -> anyhow::Result<Vec<usize>> {
    let n = deps.len();
    let mut state = vec![0u8; n];
    let mut order = Vec::with_capacity(n);
    for start in 0..n {
        if state[start] == 0 {
            dfs_topo(start, deps, &mut state, &mut order)?;
        }
    }
    Ok(order)
}

fn dfs_topo(
    node: usize,
    deps: &[Vec<usize>],
    state: &mut [u8],
    order: &mut Vec<usize>,
) -> anyhow::Result<()> {
    state[node] = 1;
    for &dep in &deps[node] {
        match state[dep] {
            1 => bail!("local_analysis_variable_cycle"),
            0 => dfs_topo(dep, deps, state, order)?,
            _ => {}
        }
    }
    state[node] = 2;
    order.push(node);
    Ok(())
}

fn sample_standard_normal(rng: &mut Drbg) -> f64 {
    // 1.0 - uniform() is strictly in (0, 1], preventing ln(0).
    let u1 = 1.0 - rng.uniform();
    let u2 = rng.uniform();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

fn sample_gamma_ge_one(shape: f64, rng: &mut Drbg) -> f64 {
    // Marsaglia-Tsang (2000) for shape >= 1.0.
    let shape_d = shape - (1.0 / 3.0);
    let scale_c = (9.0 * shape_d).sqrt().recip();
    loop {
        let normal_x = sample_standard_normal(rng);
        let base = 1.0 + scale_c * normal_x;
        if base <= 0.0 {
            continue;
        }
        let cubed_v = base * base * base;
        let uniform_u = 1.0 - rng.uniform();
        let x2 = normal_x * normal_x;
        if uniform_u < 1.0 - 0.0331 * x2 * x2 {
            return shape_d * cubed_v;
        }
        if uniform_u.ln() < 0.5 * x2 + shape_d * (1.0 - cubed_v + cubed_v.ln()) {
            return shape_d * cubed_v;
        }
    }
}

#[allow(clippy::float_cmp)]
fn sample_triangular_inverse(min: f64, mode: f64, max: f64, u: f64) -> f64 {
    if min == max {
        return min;
    }
    let range = max - min;
    let raw = if range.is_finite() {
        let f = ((mode - min) / range).clamp(0.0, 1.0);
        if u < f {
            min + range * (u * f).sqrt()
        } else {
            max - range * ((1.0 - u) * (1.0 - f)).sqrt()
        }
    } else {
        let half_range = max * 0.5 - min * 0.5;
        let f = ((mode * 0.5 - min * 0.5) / half_range).clamp(0.0, 1.0);
        if u < f {
            let offset = half_range * (u * f).sqrt();
            (min + offset) + offset
        } else {
            let offset = half_range * ((1.0 - u) * (1.0 - f)).sqrt();
            (max - offset) - offset
        }
    };
    raw.clamp(min, max)
}

#[allow(clippy::float_cmp)]
fn sample_distribution(dist: &LocalDistribution, rng: &mut Drbg) -> anyhow::Result<f64> {
    let val = match dist {
        LocalDistribution::Fixed { value } => *value,
        LocalDistribution::Uniform { min, max } => {
            if min == max {
                *min
            } else {
                min + (max - min) * rng.uniform()
            }
        }
        LocalDistribution::Triangular { min, mode, max } => {
            sample_triangular_inverse(*min, *mode, *max, rng.uniform())
        }
        LocalDistribution::Normal { mean, sd, min, max } => {
            if *sd == 0.0 {
                *mean
            } else {
                sample_normal_bounded(*mean, *sd, *min, *max, rng)?
            }
        }
        LocalDistribution::LogNormal { median, sigma } => {
            if *sigma == 0.0 {
                *median
            } else {
                let z = sample_standard_normal(rng);
                median * (sigma * z).exp()
            }
        }
        LocalDistribution::BetaPert {
            min,
            mode,
            max,
            lambda,
        } => {
            if min == max {
                *min
            } else {
                let lam = lambda.unwrap_or(4.0);
                let span = max - min;
                let alpha = 1.0 + lam * ((mode - min) / span);
                let beta = 1.0 + lam * ((max - mode) / span);
                let g1 = sample_gamma_ge_one(alpha, rng);
                let g2 = sample_gamma_ge_one(beta, rng);
                let unit = g1 / (g1 + g2);
                (min + span * unit).clamp(*min, *max)
            }
        }
        LocalDistribution::DiscreteEmpirical { values } => {
            if values.len() == 1 {
                values[0]
            } else {
                let idx = rng.row(values.len())?;
                values[idx]
            }
        }
        LocalDistribution::Derived { .. } => bail!("local_analysis_internal_derived_sample"),
    };
    ensure!(val.is_finite(), "local_analysis_nonfinite_sample");
    Ok(if val == 0.0 { 0.0 } else { val })
}

fn sample_normal_bounded(
    mean: f64,
    sd: f64,
    min: Option<f64>,
    max: Option<f64>,
    rng: &mut Drbg,
) -> anyhow::Result<f64> {
    if min.is_none() && max.is_none() {
        return Ok(mean + sd * sample_standard_normal(rng));
    }
    let lo = min.unwrap_or(f64::NEG_INFINITY);
    let hi = max.unwrap_or(f64::INFINITY);
    for _ in 0..MAX_NORMAL_REJECTIONS {
        let candidate = mean + sd * sample_standard_normal(rng);
        if candidate >= lo && candidate <= hi {
            return Ok(candidate);
        }
    }
    bail!("analysis_bounded_normal_rejection_exhausted")
}

impl CompiledDag {
    fn eval_baseline(&self) -> Vec<f64> {
        self.variables.iter().map(|v| v.baseline).collect()
    }

    fn eval_with_override(&self, target_idx: usize, value: f64) -> anyhow::Result<Vec<f64>> {
        let mut out = self.eval_baseline();
        out[target_idx] = value;
        for &idx in &self.topo_order {
            if let Some(expr) = &self.variables[idx].derived_expr {
                out[idx] = expr.eval(&out)?;
            }
        }
        Ok(out)
    }

    fn sample_draw(&self, rng: &mut Drbg, out: &mut [f64]) -> anyhow::Result<()> {
        for &idx in &self.topo_order {
            out[idx] = match &self.variables[idx].derived_expr {
                Some(expr) => expr.eval(out)?,
                None => sample_distribution(&self.variables[idx].distribution, rng)?,
            };
        }
        Ok(())
    }
}

// --- In-memory scenario preparation and mutation ---

enum ResolvedBinding {
    Exchange {
        inst_idx: usize,
        exch_idx: usize,
        var_idx: usize,
        scale: f64,
    },
    FunctionalAmount {
        var_idx: usize,
        scale: f64,
    },
}

struct PreparedScenario {
    id: String,
    working_model: NormalizedModel,
    base_amount: f64,
    method_refs: Vec<DatasetRef>,
    method_axes: Vec<MethodAxis>,
    methods: VerifiedMethods,
    bounds: Bounds,
    source_bytes_len: usize,
    normalized_owned_bytes: usize,
    bindings: Vec<ResolvedBinding>,
}

fn prepare_scenarios<F>(
    input: &LocalAnalysisInput,
    dag: &CompiledDag,
    resolve_methods: &F,
) -> anyhow::Result<(Vec<PreparedScenario>, HashMap<String, usize>)>
where
    F: Fn(&[DatasetRef]) -> anyhow::Result<VerifiedMethods>,
{
    ensure!(
        !input.scenarios.is_empty() && input.scenarios.len() <= MAX_SCENARIOS,
        "local_analysis_scenarios_invalid"
    );
    let mut scenario_map = HashMap::with_capacity(input.scenarios.len());
    let mut prepared_list = Vec::with_capacity(input.scenarios.len());

    for (idx, sc) in input.scenarios.iter().enumerate() {
        ensure!(!sc.id.trim().is_empty(), "local_analysis_scenario_id");
        ensure!(
            scenario_map.insert(sc.id.clone(), idx).is_none(),
            "local_analysis_duplicate_scenario"
        );
        let methods = resolve_methods(&sc.model_input.methods)?;
        let base_bytes = serde_json::to_vec(&sc.model_input)?;
        let prepared = local::prepare(&base_bytes, &sc.model_input, &methods)?;
        let bindings = resolve_scenario_bindings(&prepared.model, &sc.bindings, dag)?;
        let bounds = sc.model_input.limits.bounds()?;
        let normalized_owned_bytes = serde_json::to_vec(&prepared.model)?
            .len()
            .saturating_mul(32);

        prepared_list.push(PreparedScenario {
            id: sc.id.clone(),
            working_model: prepared.model,
            base_amount: sc.model_input.amount,
            method_refs: sc.model_input.methods.clone(),
            method_axes: prepared.numeric.method_axes,
            methods,
            bounds,
            source_bytes_len: base_bytes.len(),
            normalized_owned_bytes,
            bindings,
        });
    }
    Ok((prepared_list, scenario_map))
}

fn resolve_scenario_bindings(
    model: &NormalizedModel,
    bindings: &[ExchangeBinding],
    dag: &CompiledDag,
) -> anyhow::Result<Vec<ResolvedBinding>> {
    let mut resolved = Vec::with_capacity(bindings.len());
    let mut seen_exchanges = BTreeSet::new();
    let mut seen_fu = false;

    for b in bindings {
        ensure!(b.scale.is_finite(), "local_analysis_binding_scale");
        let &var_idx = dag
            .name_to_idx
            .get(&b.variable_name)
            .context("local_analysis_binding_unknown_variable")?;
        match b.target {
            BindingTarget::FunctionalAmount => {
                ensure!(
                    b.instance_id.is_none() && b.exchange_id.is_none() && !seen_fu,
                    "local_analysis_binding_invalid"
                );
                seen_fu = true;
                resolved.push(ResolvedBinding::FunctionalAmount {
                    var_idx,
                    scale: b.scale,
                });
            }
            BindingTarget::Exchange => {
                let inst_id = b
                    .instance_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .context("local_analysis_binding_instance")?;
                let exch_id = b
                    .exchange_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .context("local_analysis_binding_exchange")?;
                ensure!(
                    seen_exchanges.insert((inst_id.to_owned(), exch_id.to_owned())),
                    "local_analysis_duplicate_binding"
                );
                let inst_idx = model
                    .instances
                    .iter()
                    .position(|i| i.id == inst_id)
                    .context("local_analysis_binding_instance")?;
                let inst = &model.instances[inst_idx];
                ensure!(
                    inst.reference_exchange_id != exch_id,
                    "study_reference_override_unsupported"
                );
                let exch_idx = inst
                    .exchanges
                    .iter()
                    .position(|e| e.id == exch_id)
                    .context("local_analysis_binding_exchange")?;
                resolved.push(ResolvedBinding::Exchange {
                    inst_idx,
                    exch_idx,
                    var_idx,
                    scale: b.scale,
                });
            }
        }
    }
    Ok(resolved)
}

fn evaluate_scenario_in_memory(
    scenario: &mut PreparedScenario,
    var_values: &[f64],
) -> anyhow::Result<Vec<f64>> {
    let mut amount = scenario.base_amount;
    for binding in &scenario.bindings {
        match *binding {
            ResolvedBinding::Exchange {
                inst_idx,
                exch_idx,
                var_idx,
                scale,
            } => {
                let v = var_values[var_idx] * scale;
                ensure!(v.is_finite(), "local_analysis_nonfinite_bound_amount");
                scenario.working_model.instances[inst_idx].exchanges[exch_idx].amount =
                    if v == 0.0 { 0.0 } else { v };
            }
            ResolvedBinding::FunctionalAmount { var_idx, scale } => {
                let v = var_values[var_idx] * scale;
                ensure!(v.is_finite() && v > 0.0, "local_functional_amount");
                amount = v;
            }
        }
    }
    let (numeric, _coverage, _unmatched, _canonical_catalog_columns) = compile::compile_numeric(
        &scenario.working_model,
        &scenario.method_refs,
        None,
        scenario.source_bytes_len,
        scenario.normalized_owned_bytes,
        &scenario.methods,
        &scenario.bounds,
        Some(amount),
    )?;
    let solved = compile::solve_numeric(&numeric, &scenario.bounds)?;
    Ok(solved.h)
}

// --- Statistics: Welford, Hyndman-Fan type-7 quantiles, exact midrank Spearman ---

struct WelfordSummary {
    mean: f64,
    sd: f64,
    mcse: f64,
    min: f64,
    max: f64,
    quantiles: QuantileSummary,
}

#[allow(clippy::cast_precision_loss)]
fn count_f64(n: usize) -> anyhow::Result<f64> {
    Ok(f64::from(
        u32::try_from(n).context("local_analysis_count_limit")?,
    ))
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]
fn quantile_type7(sorted: &[f64], p: f64) -> anyhow::Result<f64> {
    ensure!(
        !sorted.is_empty() && (0.0..=1.0).contains(&p),
        "local_analysis_quantile"
    );
    let h = count_f64(sorted.len() - 1)? * p;
    let j = h.floor() as usize;
    let w = h - count_f64(j)?;
    let val = if w == 0.0 || j + 1 >= sorted.len() || sorted[j] == sorted[j + 1] {
        sorted[j]
    } else {
        sorted[j] * (1.0 - w) + sorted[j + 1] * w
    };
    ensure!(val.is_finite(), "analysis_nonfinite_statistic");
    Ok(if val == 0.0 { 0.0 } else { val })
}

fn summarize_samples(samples: &[f64]) -> anyhow::Result<WelfordSummary> {
    ensure!(samples.len() >= 2, "local_analysis_sample_count");
    let mut scale = 0.0_f64;
    for &x in samples {
        ensure!(x.is_finite(), "analysis_nonfinite_statistic");
        scale = scale.max(x.abs());
    }
    let (mean, sd, mcse) = if scale == 0.0 {
        (0.0, 0.0, 0.0)
    } else {
        let mut scaled_mean = 0.0_f64;
        let mut scaled_m2 = 0.0_f64;
        for (idx, &x) in samples.iter().enumerate() {
            let sx = x / scale;
            let n = count_f64(idx + 1)?;
            let delta = sx - scaled_mean;
            scaled_mean += delta / n;
            scaled_m2 += delta * (sx - scaled_mean);
        }
        let n_f = count_f64(samples.len())?;
        let scaled_sd = (scaled_m2 / count_f64(samples.len() - 1)?).max(0.0).sqrt();
        let scaled_mcse = scaled_sd / n_f.sqrt();
        (scaled_mean * scale, scaled_sd * scale, scaled_mcse * scale)
    };
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let min = normalize_zero(sorted[0]);
    let max = normalize_zero(sorted[sorted.len() - 1]);
    let quantiles = QuantileSummary {
        p2_5: quantile_type7(&sorted, 0.025)?,
        p5: quantile_type7(&sorted, 0.05)?,
        p50: quantile_type7(&sorted, 0.50)?,
        p95: quantile_type7(&sorted, 0.95)?,
        p97_5: quantile_type7(&sorted, 0.975)?,
    };
    ensure!(
        mean.is_finite()
            && sd.is_finite()
            && mcse.is_finite()
            && min.is_finite()
            && max.is_finite()
            && quantiles.p2_5.is_finite()
            && quantiles.p5.is_finite()
            && quantiles.p50.is_finite()
            && quantiles.p95.is_finite()
            && quantiles.p97_5.is_finite(),
        "analysis_nonfinite_statistic"
    );
    Ok(WelfordSummary {
        mean: normalize_zero(mean),
        sd: normalize_zero(sd),
        mcse: normalize_zero(mcse),
        min,
        max,
        quantiles,
    })
}

fn average_ranks(values: &[f64]) -> anyhow::Result<Vec<f64>> {
    let n = values.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
    let mut ranks = vec![0.0_f64; n];
    let mut start = 0usize;
    while start < n {
        let mut end = start + 1;
        let base_bits = normalize_zero(values[order[start]]).to_bits();
        while end < n && normalize_zero(values[order[end]]).to_bits() == base_bits {
            end += 1;
        }
        let avg_rank = f64::midpoint(count_f64(start + 1)?, count_f64(end)?);
        for &pos in &order[start..end] {
            ranks[pos] = avg_rank;
        }
        start = end;
    }
    Ok(ranks)
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Exact Spearman rank correlation with midranks for ties; returns `0.0` when either series is constant.
pub fn spearman_rank_correlation(xs: &[f64], ys: &[f64]) -> anyhow::Result<f64> {
    ensure!(
        xs.len() == ys.len() && xs.len() >= 2,
        "local_analysis_spearman_len"
    );
    let rx = average_ranks(xs)?;
    let ry = average_ranks(ys)?;
    let n = count_f64(xs.len())?;
    let mean_x = rx.iter().sum::<f64>() / n;
    let mean_y = ry.iter().sum::<f64>() / n;
    let mut cov = 0.0_f64;
    let mut var_x = 0.0_f64;
    let mut var_y = 0.0_f64;
    for (a, b) in rx.iter().zip(&ry) {
        let dx = a - mean_x;
        let dy = b - mean_y;
        cov += dx * dy;
        var_x += dx * dx;
        var_y += dy * dy;
    }
    if var_x == 0.0 || var_y == 0.0 {
        return Ok(0.0);
    }
    let rho = (cov / (var_x * var_y).sqrt()).clamp(-1.0, 1.0);
    Ok(if rho == 0.0 { 0.0 } else { rho })
}

// --- Public execution entrypoint ---

/// Execute local foreground OAT or Monte Carlo CRN analysis using a caller-supplied method resolver.
pub fn execute_local_analysis<F>(
    input: &LocalAnalysisInput,
    resolve_methods: F,
) -> anyhow::Result<LocalAnalysisResult>
where
    F: Fn(&[DatasetRef]) -> anyhow::Result<VerifiedMethods>,
{
    let started = Instant::now();
    ensure!(
        input.schema_version == INPUT_SCHEMA,
        "local_analysis_schema"
    );
    validate_seed_and_samples(input)?;
    let dag = compile_dag(&input.variables)?;
    let (mut scenarios, scenario_map) = prepare_scenarios(input, &dag, &resolve_methods)?;
    let resolved_pairs = validate_pairs(&input.pairs, &scenarios, &scenario_map)?;

    match input.mode {
        LocalAnalysisMode::Oat => run_oat(&dag, &mut scenarios, started),
        LocalAnalysisMode::MonteCarlo => {
            let sample_count = input
                .sample_count
                .context("local_analysis_sample_count_required")?;
            let seed_hex = input
                .seed_hex
                .as_deref()
                .context("local_analysis_seed_required")?;
            run_monte_carlo(
                &dag,
                &mut scenarios,
                &resolved_pairs,
                seed_hex,
                sample_count,
                started,
            )
        }
    }
}

fn validate_seed_and_samples(input: &LocalAnalysisInput) -> anyhow::Result<()> {
    if let Some(seed) = &input.seed_hex {
        ensure!(
            seed.len() == 64
                && seed
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "local_analysis_seed_invalid"
        );
    }
    if input.mode == LocalAnalysisMode::MonteCarlo {
        ensure!(input.seed_hex.is_some(), "local_analysis_seed_required");
        let n = input
            .sample_count
            .context("local_analysis_sample_count_required")?;
        ensure!(
            (MIN_SAMPLE_COUNT..=MAX_SAMPLE_COUNT).contains(&n),
            "local_analysis_sample_count_invalid"
        );
    }
    Ok(())
}

struct ResolvedPair {
    id: String,
    base_idx: usize,
    compare_idx: usize,
}

fn validate_pairs(
    pairs: &[ScenarioPair],
    scenarios: &[PreparedScenario],
    scenario_map: &HashMap<String, usize>,
) -> anyhow::Result<Vec<ResolvedPair>> {
    ensure!(pairs.len() <= MAX_PAIRS, "local_analysis_pairs_limit");
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(pairs.len());
    for p in pairs {
        ensure!(!p.id.trim().is_empty(), "local_analysis_pair_id");
        ensure!(seen.insert(p.id.clone()), "local_analysis_duplicate_pair");
        let &base_idx = scenario_map
            .get(&p.base_scenario_id)
            .context("local_analysis_pair_scenario_missing")?;
        let &compare_idx = scenario_map
            .get(&p.compare_scenario_id)
            .context("local_analysis_pair_scenario_missing")?;
        ensure!(base_idx != compare_idx, "local_analysis_pair_self");
        ensure!(
            scenarios[base_idx].method_refs == scenarios[compare_idx].method_refs,
            "local_analysis_pair_methods_mismatch"
        );
        out.push(ResolvedPair {
            id: p.id.clone(),
            base_idx,
            compare_idx,
        });
    }
    Ok(out)
}

fn run_oat(
    dag: &CompiledDag,
    scenarios: &mut [PreparedScenario],
    started: Instant,
) -> anyhow::Result<LocalAnalysisResult> {
    let baseline_vars = dag.eval_baseline();
    let mut scenario_results = Vec::with_capacity(scenarios.len());

    for sc in scenarios.iter_mut() {
        let base_h = evaluate_scenario_in_memory(sc, &baseline_vars)?;
        let mut rows = Vec::new();
        for (v_idx, var) in dag.variables.iter().enumerate() {
            if var.derived_expr.is_some() {
                continue;
            }
            let low_vars = dag.eval_with_override(v_idx, var.oat_low)?;
            let high_vars = dag.eval_with_override(v_idx, var.oat_high)?;
            let low_h = evaluate_scenario_in_memory(sc, &low_vars)?;
            let high_h = evaluate_scenario_in_memory(sc, &high_vars)?;
            for (m_idx, axis) in sc.method_axes.iter().enumerate() {
                let baseline = base_h[m_idx];
                let low_value = low_h[m_idx];
                let high_value = high_h[m_idx];
                let low_delta = low_value - baseline;
                let high_delta = high_value - baseline;
                let swing = (high_value - low_value).abs();
                rows.push(OatVariableMethodResult {
                    variable_name: var.name.clone(),
                    method_id: axis.id.clone(),
                    method_version: axis.version.clone(),
                    unit: axis.unit.clone(),
                    variable_baseline: var.baseline,
                    variable_low: var.oat_low,
                    variable_high: var.oat_high,
                    baseline,
                    low_value,
                    high_value,
                    low_delta,
                    high_delta,
                    swing,
                });
            }
        }
        rows.sort_by(|a, b| {
            b.swing
                .total_cmp(&a.swing)
                .then_with(|| a.method_id.cmp(&b.method_id))
                .then_with(|| a.variable_name.cmp(&b.variable_name))
        });
        scenario_results.push(ScenarioAnalysisResult {
            id: sc.id.clone(),
            methods: sc.method_axes.clone(),
            oat: rows,
            monte_carlo: vec![],
            spearman: vec![],
        });
    }

    Ok(LocalAnalysisResult {
        schema_version: RESULT_SCHEMA.into(),
        mode: LocalAnalysisMode::Oat,
        engine: "tiangong-native".into(),
        engine_version: env!("CARGO_PKG_VERSION").into(),
        profile: local::PROFILE.into(),
        generator: None,
        seed_hex: None,
        sample_count: None,
        elapsed_millis: u64::try_from(started.elapsed().as_millis())?,
        scenarios: scenario_results,
        pairs: vec![],
    })
}

fn run_monte_carlo(
    dag: &CompiledDag,
    scenarios: &mut [PreparedScenario],
    pairs: &[ResolvedPair],
    seed_hex: &str,
    sample_count: usize,
    started: Instant,
) -> anyhow::Result<LocalAnalysisResult> {
    let seed = hex::decode(seed_hex)?;
    let mut rng = Drbg::instantiate(&seed, &[], GENERATOR.as_bytes());
    let num_vars = dag.variables.len();

    let mut var_history: Vec<Vec<f64>> = vec![Vec::with_capacity(sample_count); num_vars];
    let mut sc_history: Vec<Vec<Vec<f64>>> = scenarios
        .iter()
        .map(|s| vec![Vec::with_capacity(sample_count); s.method_axes.len()])
        .collect();
    let mut pair_history: Vec<Vec<Vec<f64>>> = pairs
        .iter()
        .map(|p| vec![Vec::with_capacity(sample_count); scenarios[p.base_idx].method_axes.len()])
        .collect();

    let mut draw = vec![0.0_f64; num_vars];
    let mut iter_outputs: Vec<Vec<f64>> = vec![Vec::new(); scenarios.len()];

    for _ in 0..sample_count {
        dag.sample_draw(&mut rng, &mut draw)?;
        for (v_idx, &val) in draw.iter().enumerate() {
            var_history[v_idx].push(val);
        }
        for (s_idx, sc) in scenarios.iter_mut().enumerate() {
            let h = evaluate_scenario_in_memory(sc, &draw)?;
            for (m_idx, &val) in h.iter().enumerate() {
                sc_history[s_idx][m_idx].push(val);
            }
            iter_outputs[s_idx] = h;
        }
        for (p_idx, pair) in pairs.iter().enumerate() {
            let base_h = &iter_outputs[pair.base_idx];
            let comp_h = &iter_outputs[pair.compare_idx];
            for (m_idx, (c, b)) in comp_h.iter().zip(base_h).enumerate() {
                pair_history[p_idx][m_idx].push(c - b);
            }
        }
    }

    let scenario_results = build_mc_scenario_results(dag, scenarios, &var_history, &sc_history)?;
    let pair_results = build_mc_pair_results(dag, scenarios, pairs, &var_history, &pair_history)?;

    Ok(LocalAnalysisResult {
        schema_version: RESULT_SCHEMA.into(),
        mode: LocalAnalysisMode::MonteCarlo,
        engine: "tiangong-native".into(),
        engine_version: env!("CARGO_PKG_VERSION").into(),
        profile: local::PROFILE.into(),
        generator: Some(GENERATOR.into()),
        seed_hex: Some(seed_hex.to_owned()),
        sample_count: Some(sample_count),
        elapsed_millis: u64::try_from(started.elapsed().as_millis())?,
        scenarios: scenario_results,
        pairs: pair_results,
    })
}

fn build_mc_scenario_results(
    dag: &CompiledDag,
    scenarios: &[PreparedScenario],
    var_history: &[Vec<f64>],
    sc_history: &[Vec<Vec<f64>>],
) -> anyhow::Result<Vec<ScenarioAnalysisResult>> {
    let mut results = Vec::with_capacity(scenarios.len());
    for (s_idx, sc) in scenarios.iter().enumerate() {
        let mut stats = Vec::with_capacity(sc.method_axes.len());
        let mut spearman = Vec::new();
        for (m_idx, axis) in sc.method_axes.iter().enumerate() {
            let ys = &sc_history[s_idx][m_idx];
            let summary = summarize_samples(ys)?;
            stats.push(MethodSummaryStats {
                method_id: axis.id.clone(),
                method_version: axis.version.clone(),
                unit: axis.unit.clone(),
                sample_count: ys.len(),
                mean: summary.mean,
                sd: summary.sd,
                mcse: summary.mcse,
                min: summary.min,
                max: summary.max,
                quantiles: summary.quantiles,
            });
            for (v_idx, var) in dag.variables.iter().enumerate() {
                spearman.push(SpearmanCorrelation {
                    variable_name: var.name.clone(),
                    method_id: axis.id.clone(),
                    method_version: axis.version.clone(),
                    rho: spearman_rank_correlation(&var_history[v_idx], ys)?,
                });
            }
        }
        sort_spearman(&mut spearman);
        results.push(ScenarioAnalysisResult {
            id: sc.id.clone(),
            methods: sc.method_axes.clone(),
            oat: vec![],
            monte_carlo: stats,
            spearman,
        });
    }
    Ok(results)
}

fn build_mc_pair_results(
    dag: &CompiledDag,
    scenarios: &[PreparedScenario],
    pairs: &[ResolvedPair],
    var_history: &[Vec<f64>],
    pair_history: &[Vec<Vec<f64>>],
) -> anyhow::Result<Vec<PairedScenarioResult>> {
    let mut results = Vec::with_capacity(pairs.len());
    for (p_idx, pair) in pairs.iter().enumerate() {
        let base_sc = &scenarios[pair.base_idx];
        let comp_sc = &scenarios[pair.compare_idx];
        let mut methods_out = Vec::with_capacity(base_sc.method_axes.len());
        let mut spearman = Vec::new();
        for (m_idx, axis) in base_sc.method_axes.iter().enumerate() {
            let deltas = &pair_history[p_idx][m_idx];
            let summary = summarize_samples(deltas)?;
            let less_count = deltas.iter().filter(|&&d| d < 0.0).count();
            let prob_less = count_f64(less_count)? / count_f64(deltas.len())?;
            methods_out.push(PairedMethodStats {
                method_id: axis.id.clone(),
                method_version: axis.version.clone(),
                unit: axis.unit.clone(),
                sample_count: deltas.len(),
                mean: summary.mean,
                sd: summary.sd,
                mcse: summary.mcse,
                min: summary.min,
                max: summary.max,
                quantiles: summary.quantiles,
                prob_compare_less_than_base: prob_less,
            });
            for (v_idx, var) in dag.variables.iter().enumerate() {
                spearman.push(SpearmanCorrelation {
                    variable_name: var.name.clone(),
                    method_id: axis.id.clone(),
                    method_version: axis.version.clone(),
                    rho: spearman_rank_correlation(&var_history[v_idx], deltas)?,
                });
            }
        }
        sort_spearman(&mut spearman);
        results.push(PairedScenarioResult {
            id: pair.id.clone(),
            base_scenario_id: base_sc.id.clone(),
            compare_scenario_id: comp_sc.id.clone(),
            methods: methods_out,
            spearman,
        });
    }
    Ok(results)
}

fn sort_spearman(rows: &mut [SpearmanCorrelation]) {
    rows.sort_by(|a, b| {
        b.rho
            .abs()
            .total_cmp(&a.rho.abs())
            .then_with(|| a.method_id.cmp(&b.method_id))
            .then_with(|| a.variable_name.cmp(&b.variable_name))
    });
}

/// Collect unique method UUIDs across all scenarios so the CLI can load the indexed static cache once.
pub fn collect_method_uuids(input: &LocalAnalysisInput) -> anyhow::Result<BTreeSet<uuid::Uuid>> {
    let mut ids = BTreeSet::new();
    for sc in &input.scenarios {
        for m in &sc.model_input.methods {
            ids.insert(uuid::Uuid::parse_str(&m.id).context("study_exact_method_missing")?);
        }
    }
    Ok(ids)
}

/// Helper for mapping scenario IDs when inspecting results.
#[must_use]
pub fn scenario_index_by_id(result: &LocalAnalysisResult) -> BTreeMap<&str, usize> {
    result
        .scenarios
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.as_str(), i))
        .collect()
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;
    use crate::study::compile::{Factor, VerifiedMethods};
    use serde_json::json;

    const TEST_SEED: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn synthetic_methods() -> VerifiedMethods {
        VerifiedMethods {
            axes: vec![MethodAxis {
                id: "gwp".into(),
                version: "1".into(),
                unit: "kg CO2-eq".into(),
            }],
            factors: vec![vec![
                Factor {
                    flow: DatasetRef {
                        id: "co2".into(),
                        version: "1".into(),
                    },
                    direction: "Output".into(),
                    value: 1.0,
                },
                Factor {
                    flow: DatasetRef {
                        id: "ch4".into(),
                        version: "1".into(),
                    },
                    direction: "Output".into(),
                    value: 10.0,
                },
            ]],
            source_hash: "synthetic".into(),
            canonical_catalog_flows: BTreeSet::new(),
        }
    }

    fn simple_model(co2: f64, ch4: f64) -> ModelInput {
        let r = |id: &str| json!({"@refObjectId": id, "@version": "1"});
        let flow = |id: &str, kind: &str| json!({"flowDataSet":{"flowInformation":{"dataSetInformation":{"common:UUID":id},"quantitativeReference":{"referenceToReferenceFlowProperty":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"flowProperties":{"flowProperty":{"@dataSetInternalID":"0","meanValue":"1","referenceToFlowPropertyDataSet":r("mass")}},"modellingAndValidation":{"LCIMethod":{"typeOfDataSet":kind}}}});
        let proc = json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"p"},"quantitativeReference":{"referenceToReferenceFlow":"ref"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
            {"@dataSetInternalID":"ref","referenceToFlowDataSet":r("prod"),"exchangeDirection":"Output","resultingAmount":1.0},
            {"@dataSetInternalID":"e1","referenceToFlowDataSet":r("co2"),"exchangeDirection":"Output","resultingAmount":co2},
            {"@dataSetInternalID":"e2","referenceToFlowDataSet":r("ch4"),"exchangeDirection":"Output","resultingAmount":ch4}
        ]}}});
        let model = json!({"lifeCycleModelDataSet":{"lifeCycleModelInformation":{"dataSetInformation":{"common:UUID":"m"},"quantitativeReference":{"referenceToReferenceProcess":"a"},"technology":{"processes":{"processInstance":[
            {"@dataSetInternalID":"a","referenceToProcess":r("p"),"connections":{"outputExchange":[]}}
        ]}}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}}}});
        let fp = json!({"flowPropertyDataSet":{"flowPropertiesInformation":{"dataSetInformation":{"common:UUID":"mass"},"quantitativeReference":{"referenceToReferenceUnitGroup":r("kg")}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}}}});
        let ug = json!({"unitGroupDataSet":{"unitGroupInformation":{"dataSetInformation":{"common:UUID":"kg"},"quantitativeReference":{"referenceToReferenceUnit":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"units":{"unit":{"@dataSetInternalID":"0","name":"kg","meanValue":"1"}}}});
        ModelInput {
            schema_version: "lca.model-input.v1".into(),
            model,
            datasets: vec![
                proc,
                flow("prod", "Product flow"),
                flow("co2", "Elementary flow"),
                flow("ch4", "Elementary flow"),
                fp,
                ug,
            ],
            backgrounds: vec![],
            methods: vec![DatasetRef {
                id: "gwp".into(),
                version: "1".into(),
            }],
            amount: 1.0,
            cutoffs: vec![],
            limits: local::LocalLimits::default(),
        }
    }

    #[test]
    fn oat_ranks_tornado_swings_and_propagates_derived_dag() {
        let input = LocalAnalysisInput {
            schema_version: INPUT_SCHEMA.into(),
            mode: LocalAnalysisMode::Oat,
            seed_hex: None,
            sample_count: None,
            variables: vec![
                LocalVariable {
                    name: "small".into(),
                    baseline: Some(10.0),
                    distribution: LocalDistribution::Uniform {
                        min: 9.0,
                        max: 11.0,
                    },
                    oat_low: None,
                    oat_high: None,
                },
                LocalVariable {
                    name: "big".into(),
                    baseline: Some(5.0),
                    distribution: LocalDistribution::Fixed { value: 5.0 },
                    oat_low: Some(2.0),
                    oat_high: Some(8.0),
                },
                LocalVariable {
                    name: "derived_ch4".into(),
                    baseline: None,
                    distribution: LocalDistribution::Derived {
                        expr: "big * 2 + 1".into(),
                    },
                    oat_low: None,
                    oat_high: None,
                },
            ],
            scenarios: vec![LocalAnalysisScenario {
                id: "base".into(),
                model_input: simple_model(10.0, 1.0),
                bindings: vec![
                    ExchangeBinding {
                        target: BindingTarget::Exchange,
                        instance_id: Some("a".into()),
                        exchange_id: Some("e1".into()),
                        variable_name: "small".into(),
                        scale: 1.0,
                    },
                    ExchangeBinding {
                        target: BindingTarget::Exchange,
                        instance_id: Some("a".into()),
                        exchange_id: Some("e2".into()),
                        variable_name: "derived_ch4".into(),
                        scale: 1.0,
                    },
                ],
            }],
            pairs: vec![],
        };

        let result = execute_local_analysis(&input, |_| Ok(synthetic_methods())).unwrap();
        let oat = &result.scenarios[0].oat;
        assert_eq!(oat.len(), 2);
        // big: ch4 goes from 5 to 17 (x10 = 50 to 170), swing = 120.
        // small: co2 goes from 9 to 11 (x1), swing = 2.
        assert_eq!(oat[0].variable_name, "big");
        assert!((oat[0].baseline - 120.0).abs() <= 1e-12);
        assert!((oat[0].low_value - 60.0).abs() <= 1e-12);
        assert!((oat[0].high_value - 180.0).abs() <= 1e-12);
        assert!((oat[0].swing - 120.0).abs() <= 1e-12);
        assert_eq!(oat[1].variable_name, "small");
        assert!((oat[1].swing - 2.0).abs() <= 1e-12);
    }

    #[test]
    fn all_seven_distributions_including_sigma_zero_lognormal_and_beta_pert_work() {
        let seed = hex::decode(TEST_SEED).unwrap();
        let mut rng = Drbg::instantiate(&seed, &[], GENERATOR.as_bytes());

        // LogNormal sigma == 0.0 must deterministically return median (BAFU compatibility).
        let ln_zero = LocalDistribution::LogNormal {
            median: 42.5,
            sigma: 0.0,
        };
        for _ in 0..20 {
            assert_eq!(sample_distribution(&ln_zero, &mut rng).unwrap(), 42.5);
        }

        // Normal sd == 0.0 must deterministically return mean.
        let norm_zero = LocalDistribution::Normal {
            mean: 7.25,
            sd: 0.0,
            min: None,
            max: None,
        };
        assert_eq!(sample_distribution(&norm_zero, &mut rng).unwrap(), 7.25);

        // Fixed
        assert_eq!(
            sample_distribution(&LocalDistribution::Fixed { value: 3.5 }, &mut rng).unwrap(),
            3.5
        );

        // Uniform, Triangular, Normal (bounded), LogNormal (sigma > 0), BetaPert, DiscreteEmpirical
        let draws = 4000;
        let mut pert_sum = 0.0;
        let mut emp_counts = [0usize; 3];
        let pert = LocalDistribution::BetaPert {
            min: 1.0,
            mode: 2.0,
            max: 7.0,
            lambda: Some(4.0),
        };
        let tri = LocalDistribution::Triangular {
            min: 1.0,
            mode: 3.0,
            max: 5.0,
        };
        let unif = LocalDistribution::Uniform { min: 2.0, max: 6.0 };
        let norm = LocalDistribution::Normal {
            mean: 10.0,
            sd: 2.0,
            min: Some(6.0),
            max: Some(14.0),
        };
        let ln = LocalDistribution::LogNormal {
            median: 10.0,
            sigma: 0.2,
        };
        let emp = LocalDistribution::DiscreteEmpirical {
            values: vec![1.0, 5.0, 9.0],
        };
        for _ in 0..draws {
            let unif_val = sample_distribution(&unif, &mut rng).unwrap();
            assert!((2.0..=6.0).contains(&unif_val));
            let tri_val = sample_distribution(&tri, &mut rng).unwrap();
            assert!((1.0..=5.0).contains(&tri_val));
            let norm_val = sample_distribution(&norm, &mut rng).unwrap();
            assert!((6.0..=14.0).contains(&norm_val));
            let ln_val = sample_distribution(&ln, &mut rng).unwrap();
            assert!(ln_val > 0.0 && ln_val.is_finite());
            let pert_val = sample_distribution(&pert, &mut rng).unwrap();
            assert!((1.0..=7.0).contains(&pert_val));
            pert_sum += pert_val;
            let emp_val = sample_distribution(&emp, &mut rng).unwrap();
            if (emp_val - 1.0).abs() < 1e-12 {
                emp_counts[0] += 1;
            } else if (emp_val - 5.0).abs() < 1e-12 {
                emp_counts[1] += 1;
            } else {
                emp_counts[2] += 1;
            }
        }
        // Expected PERT mean = (1 + 4*2 + 7) / 6 = 16/6 = 2.6667
        let pert_mean = pert_sum / f64::from(draws);
        assert!(
            (pert_mean - (16.0 / 6.0)).abs() < 0.08,
            "pert_mean={pert_mean}"
        );
        assert!(emp_counts.iter().all(|&c| c > 1000));
    }

    #[test]
    fn dag_rejects_cycles_and_unknown_symbols() {
        let cycle = vec![
            LocalVariable {
                name: "a".into(),
                baseline: None,
                distribution: LocalDistribution::Derived {
                    expr: "b + 1".into(),
                },
                oat_low: None,
                oat_high: None,
            },
            LocalVariable {
                name: "b".into(),
                baseline: None,
                distribution: LocalDistribution::Derived {
                    expr: "a * 2".into(),
                },
                oat_low: None,
                oat_high: None,
            },
        ];
        assert!(
            compile_dag(&cycle)
                .unwrap_err()
                .to_string()
                .contains("local_analysis_variable_cycle")
        );

        let unknown = vec![LocalVariable {
            name: "a".into(),
            baseline: None,
            distribution: LocalDistribution::Derived {
                expr: "missing_var + 1".into(),
            },
            oat_low: None,
            oat_high: None,
        }];
        assert!(
            compile_dag(&unknown)
                .unwrap_err()
                .to_string()
                .contains("local_analysis_unknown_variable")
        );
    }

    fn paired_crn_input() -> LocalAnalysisInput {
        LocalAnalysisInput {
            schema_version: INPUT_SCHEMA.into(),
            mode: LocalAnalysisMode::MonteCarlo,
            seed_hex: Some(TEST_SEED.into()),
            sample_count: Some(200),
            variables: vec![
                LocalVariable {
                    name: "shared".into(),
                    baseline: Some(500.0),
                    distribution: LocalDistribution::Uniform {
                        min: 100.0,
                        max: 1000.0,
                    },
                    oat_low: None,
                    oat_high: None,
                },
                LocalVariable {
                    name: "diff_noise".into(),
                    baseline: Some(0.0),
                    distribution: LocalDistribution::Uniform {
                        min: -0.5,
                        max: 0.5,
                    },
                    oat_low: None,
                    oat_high: None,
                },
                LocalVariable {
                    name: "base_co2".into(),
                    baseline: None,
                    distribution: LocalDistribution::Derived {
                        expr: "shared + 10 + diff_noise".into(),
                    },
                    oat_low: None,
                    oat_high: None,
                },
                LocalVariable {
                    name: "alt_co2".into(),
                    baseline: None,
                    distribution: LocalDistribution::Derived {
                        expr: "shared + 8".into(),
                    },
                    oat_low: None,
                    oat_high: None,
                },
                LocalVariable {
                    name: "point_mass".into(),
                    baseline: Some(1.0),
                    distribution: LocalDistribution::LogNormal {
                        median: 1.0,
                        sigma: 0.0,
                    },
                    oat_low: None,
                    oat_high: None,
                },
            ],
            scenarios: vec![
                LocalAnalysisScenario {
                    id: "base".into(),
                    model_input: simple_model(510.0, 0.0),
                    bindings: vec![
                        ExchangeBinding {
                            target: BindingTarget::Exchange,
                            instance_id: Some("a".into()),
                            exchange_id: Some("e1".into()),
                            variable_name: "base_co2".into(),
                            scale: 1.0,
                        },
                        ExchangeBinding {
                            target: BindingTarget::FunctionalAmount,
                            instance_id: None,
                            exchange_id: None,
                            variable_name: "point_mass".into(),
                            scale: 1.0,
                        },
                    ],
                },
                LocalAnalysisScenario {
                    id: "alt".into(),
                    model_input: simple_model(508.0, 0.0),
                    bindings: vec![ExchangeBinding {
                        target: BindingTarget::Exchange,
                        instance_id: Some("a".into()),
                        exchange_id: Some("e1".into()),
                        variable_name: "alt_co2".into(),
                        scale: 1.0,
                    }],
                },
            ],
            pairs: vec![ScenarioPair {
                id: "alt-vs-base".into(),
                base_scenario_id: "base".into(),
                compare_scenario_id: "alt".into(),
            }],
        }
    }

    #[test]
    fn paired_crn_cancels_shared_variance_and_computes_exact_prob_and_spearman() {
        // Both base and alt share huge uncertain variable `shared` (Uniform [100, 1000]).
        // base = shared + 10.0 + diff_noise; alt = shared + 8.0 => delta = -2.0 - diff_noise.
        let input = paired_crn_input();
        let result = execute_local_analysis(&input, |_| Ok(synthetic_methods())).unwrap();
        let replay = execute_local_analysis(&input, |_| Ok(synthetic_methods())).unwrap();
        assert_eq!(result.scenarios, replay.scenarios);
        assert_eq!(result.pairs, replay.pairs);

        // Verify JSON quantile keys p2_5 and p97_5 explicitly.
        let as_json = serde_json::to_value(&result).unwrap();
        assert!(as_json["scenarios"][0]["monteCarlo"][0]["quantiles"]["p2_5"].is_number());
        assert!(as_json["scenarios"][0]["monteCarlo"][0]["quantiles"]["p97_5"].is_number());

        let base_sd = result.scenarios[0].monte_carlo[0].sd;
        let pair_stats = &result.pairs[0].methods[0];
        assert!(base_sd > 200.0, "base_sd={base_sd}");
        assert!(
            pair_stats.sd < 0.5,
            "CRN must cancel shared variance: sd={}",
            pair_stats.sd
        );
        assert!((pair_stats.mean - (-2.0)).abs() < 0.15);
        assert!((pair_stats.prob_compare_less_than_base - 1.0).abs() <= 1e-12);

        // Delta = -2.0 - diff_noise -> strictly monotone decreasing in diff_noise => Spearman rho == -1.0!
        let diff_sp = result.pairs[0]
            .spearman
            .iter()
            .find(|r| r.variable_name == "diff_noise")
            .unwrap();
        assert!((diff_sp.rho - (-1.0)).abs() <= 1e-12, "rho={}", diff_sp.rho);
        let pm_sp = result.pairs[0]
            .spearman
            .iter()
            .find(|r| r.variable_name == "point_mass")
            .unwrap();
        assert!((pm_sp.rho - 0.0).abs() <= 1e-12);
    }

    #[test]
    fn spearman_handles_monotone_and_exact_midrank_ties() {
        let x = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        let y_pos = vec![10.0, 20.0, 35.0, 80.0, 99.0];
        let y_neg = vec![99.0, 80.0, 35.0, 20.0, 10.0];
        assert!((spearman_rank_correlation(&x, &y_pos).unwrap() - 1.0).abs() <= 1e-12);
        assert!((spearman_rank_correlation(&x, &y_neg).unwrap() - (-1.0)).abs() <= 1e-12);

        // Exact average ranks with ties:
        // x = [1, 2, 2, 4] -> ranks [1.0, 2.5, 2.5, 4.0], mean = 2.5, dx = [-1.5, 0, 0, 1.5], var = 4.5
        // y = [10, 20, 30, 40] -> ranks [1, 2, 3, 4], mean = 2.5, dy = [-1.5, -0.5, 0.5, 1.5], var = 5.0
        // cov = (-1.5)*(-1.5) + 0 + 0 + 1.5*1.5 = 4.5 -> rho = 4.5 / sqrt(4.5 * 5.0) = sqrt(0.9)
        let xt = vec![1.0, 2.0, 2.0, 4.0];
        let yt = vec![10.0, 20.0, 30.0, 40.0];
        let rho = spearman_rank_correlation(&xt, &yt).unwrap();
        assert!((rho - 0.9_f64.sqrt()).abs() <= 1e-12, "rho={rho}");

        // Constant series returns 0.0 (not NaN)
        assert_eq!(
            spearman_rank_correlation(&[2.0, 2.0, 2.0], &[1.0, 2.0, 3.0]).unwrap(),
            0.0
        );
    }

    #[test]
    fn expr_parser_handles_precedence_left_associativity_and_divide_by_zero() {
        let names = HashMap::from([("x".into(), 0usize), ("y".into(), 1usize)]);
        let vals = [10.0, 2.0];
        let (e1, _) = ExprParser::parse("x - 3 - y", &names).unwrap();
        assert!((e1.eval(&vals).unwrap() - 5.0).abs() <= 1e-12);
        let (e2, _) = ExprParser::parse("20 / 4 / y", &names).unwrap();
        assert!((e2.eval(&vals).unwrap() - 2.5).abs() <= 1e-12);
        let (e3, _) = ExprParser::parse("-3 * (-1.5e1 + x)", &names).unwrap();
        assert!((e3.eval(&vals).unwrap() - 15.0).abs() <= 1e-12);
        let (e4, _) = ExprParser::parse("x / (y - 2)", &names).unwrap();
        assert!(
            e4.eval(&vals)
                .unwrap_err()
                .to_string()
                .contains("local_analysis_expr_divide_by_zero")
        );
    }

    #[test]
    fn triangular_and_sample_statistics_avoid_large_magnitude_overflow() {
        // P2-02 (a): Triangular inverse CDF at large scale avoids range * (mode - min) overflow.
        let expected_tri = 1e200 * 0.5_f64.sqrt();
        let actual_tri = sample_triangular_inverse(0.0, 1e200, 1e200, 0.5);
        assert!(actual_tri.is_finite());
        assert!(
            (actual_tri - expected_tri).abs() <= 1e-12 * expected_tri,
            "actual_tri={actual_tri:e} expected_tri={expected_tri:e}"
        );
        assert!(actual_tri < 1e200);

        let seed = hex::decode(TEST_SEED).unwrap();
        let mut rng = Drbg::instantiate(&seed, &[], GENERATOR.as_bytes());
        let big_tri = LocalDistribution::Triangular {
            min: 0.0,
            mode: 1e200,
            max: 1e200,
        };
        let mut below_max = 0usize;
        for _ in 0..100 {
            let draw = sample_distribution(&big_tri, &mut rng).unwrap();
            assert!(draw.is_finite() && (0.0..=1e200).contains(&draw));
            if draw < 1e200 {
                below_max += 1;
            }
        }
        assert_eq!(below_max, 100);

        // P2-02 (b): Max-abs scaled statistics produce exact finite mean, sd, mcse for [0.0, 1e200].
        let summary = summarize_samples(&[0.0, 1e200]).unwrap();
        let expected_sd = 1e200 * 0.5_f64.sqrt();
        assert!(summary.mean.is_finite() && summary.sd.is_finite() && summary.mcse.is_finite());
        assert!((summary.mean - 5e199).abs() <= 1e-12 * 5e199);
        assert!((summary.sd - expected_sd).abs() <= 1e-12 * expected_sd);
        assert!((summary.mcse - 5e199).abs() <= 1e-12 * 5e199);
        assert_eq!(summary.min, 0.0);
        assert_eq!(summary.max, 1e200);

        // All-zero samples remain exact zero without division by zero.
        let zero_summary = summarize_samples(&[0.0, 0.0, 0.0]).unwrap();
        assert_eq!(zero_summary.mean, 0.0);
        assert_eq!(zero_summary.sd, 0.0);
        assert_eq!(zero_summary.mcse, 0.0);

        // Truly non-representable standard deviation fails closed with analysis_nonfinite_statistic.
        let err = summarize_samples(&[-f64::MAX, f64::MAX])
            .err()
            .expect("sd of [-f64::MAX, f64::MAX] exceeds f64::MAX")
            .to_string();
        assert!(err.contains("analysis_nonfinite_statistic"), "{err}");
    }

    #[test]
    fn bounded_normal_fails_closed_on_rejection_exhaustion_without_clamping() {
        let seed = hex::decode(TEST_SEED).unwrap();
        let mut rng = Drbg::instantiate(&seed, &[], GENERATOR.as_bytes());

        // Extreme far-tail bounds [40, 41] on N(0, 1) must fail closed instead of clamping to 40.0.
        let unreachable = LocalDistribution::Normal {
            mean: 0.0,
            sd: 1.0,
            min: Some(40.0),
            max: Some(41.0),
        };
        let err = sample_distribution(&unreachable, &mut rng)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("analysis_bounded_normal_rejection_exhausted"),
            "{err}"
        );

        // Feasible bounds [0, 2] on N(0, 1) succeed cleanly across draws.
        let feasible = LocalDistribution::Normal {
            mean: 0.0,
            sd: 1.0,
            min: Some(0.0),
            max: Some(2.0),
        };
        for _ in 0..500 {
            let draw = sample_distribution(&feasible, &mut rng).unwrap();
            assert!((0.0..=2.0).contains(&draw), "draw={draw}");
        }
    }
}
