//! Worker-owned calculation semantics. Other services only store/compare the digest.
use std::sync::OnceLock;

pub const DEFAULT_PROVIDER_LINEAGE_POLICY: &str = "volume-lineage-evidence-v2";
pub const ANNUAL_VOLUME_POLICY: &str = "explicit-missing-volume.v1";
pub const BIOSPHERE_AXIS_POLICY: &str = "flow-version-direction-v1";
// Snapshot HDF5 stores a JSON envelope. Its binary64 decode policy affects
// live matrix coefficients even when the registered object bytes are intact.
pub const JSON_NUMBER_POLICY: &str = "binary64-roundtrip.v1";
pub const SOLVER_SEMANTICS_VERSION: &str = "sparse-signed-flow-balance.v3";

/// Ordinary solves and their readiness probes must use the same matrix policy.
/// Legacy solver-core constructors retain a coefficient threshold.
#[must_use]
pub fn solver(
    capacity_bytes: usize,
    admission_fill_in_multiplier: f64,
) -> solver_core::SolverService {
    solver_core::SolverService::with_exact_zero_policy(capacity_bytes, admission_fill_in_multiplier)
}

#[must_use]
pub fn probe_solver() -> solver_core::SolverService {
    solver(solver_core::FactorizationCache::DEFAULT_CAPACITY_BYTES, 8.0)
}

#[must_use]
pub fn descriptor() -> String {
    serde_json::json!({
        "schema": "lca.calculation-contract.v1",
        "engine": "solver-worker",
        "numerical_policy": crate::NUMERICAL_SNAPSHOT_POLICY_VERSION,
        "allocation_semantics": crate::tidas_process_semantics::TIDAS_ALLOCATION_SEMANTICS_VERSION,
        "source_fingerprint_schema": crate::NUMERICAL_SOURCE_FINGERPRINT_SCHEMA,
        "lcia_selection": crate::lcia_nonregional::POLICY,
        "lcia_defaults_sha256": crate::calculation_evidence::sha256_bytes(crate::lcia_nonregional::DEFAULTS),
        "default_provider_lineage_policy": DEFAULT_PROVIDER_LINEAGE_POLICY,
        "annual_volume_policy": ANNUAL_VOLUME_POLICY,
        "biosphere_axis_policy": BIOSPHERE_AXIS_POLICY,
        "json_number_policy": JSON_NUMBER_POLICY,
        "solver_semantics": SOLVER_SEMANTICS_VERSION
    }).to_string()
}

#[must_use]
pub fn fingerprint() -> &'static str {
    static FINGERPRINT: OnceLock<String> = OnceLock::new();
    FINGERPRINT.get_or_init(|| crate::calculation_evidence::sha256_bytes(descriptor().as_bytes()))
}

pub fn ensure_current(recorded: Option<&str>) -> anyhow::Result<()> {
    anyhow::ensure!(
        recorded == Some(fingerprint()),
        "calculation_contract_mismatch: rebuild with the requested calculation implementation"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn small_nonzero_entries_survive_ordinary_unit_and_batch_solves() {
        use solver_core::{ModelSparseData, NumericOptions, SolveOptions, SparseTriplet};
        let term = |row, col, value| SparseTriplet { row, col, value };
        let snapshot = uuid::Uuid::new_v4();
        // The first demand also consumes a trace amount of the second process.
        let data = ModelSparseData {
            model_version: snapshot,
            process_count: 2,
            flow_count: 4,
            impact_count: 3,
            technosphere_entries: vec![term(1, 0, 1e-16)],
            biosphere_entries: vec![
                term(0, 0, -2e-16),
                term(0, 0, 1e-16),
                term(1, 0, 1e16),
                term(2, 1, 1e16),
                term(3, 0, 1e-16),
                term(3, 0, -1e-16),
                term(3, 1, -0.0),
            ],
            characterization_factors: vec![term(0, 0, 1e16), term(1, 1, 1e-16), term(2, 2, 1.0)],
        };
        for solver in [super::solver(16 * 1024 * 1024, 8.0), super::probe_solver()] {
            let opts = NumericOptions::default();
            let diag = solver.prepare(&data, opts).unwrap().diagnostics;
            assert_eq!((diag.m_nnz, diag.b_nnz, diag.c_nnz), (3, 3, 3));
            let unit = solver
                .solve_one(snapshot, opts, &[1.0, 0.0], SolveOptions::default())
                .unwrap();
            assert_eq!(unit.g.unwrap(), vec![-1e-16, 1e16, 1.0, 0.0]);
            assert_eq!(unit.h.unwrap(), vec![-1.0, 1.0, 1.0]);
            let batch = solver
                .solve_batch(
                    snapshot,
                    opts,
                    &[vec![1.0, 0.0], vec![0.0, 1.0]],
                    SolveOptions {
                        return_x: false,
                        return_g: false,
                        return_h: true,
                    },
                )
                .unwrap();
            assert_eq!(batch.items[0].h.as_deref(), Some(&[-1.0, 1.0, 1.0][..]));
            assert_eq!(batch.items[1].h.as_deref(), Some(&[0.0, 0.0, 1e16][..]));
            assert!(batch.items.iter().all(|r| r.x.is_none() && r.g.is_none()));
        }
    }

    #[test]
    fn descriptor_is_stable_and_bound_to_executable_defaults() {
        let descriptor = super::descriptor();
        assert_eq!(
            super::fingerprint(),
            crate::calculation_evidence::sha256_bytes(descriptor.as_bytes())
        );
        let value: serde_json::Value = serde_json::from_str(&descriptor).unwrap();
        assert_eq!(
            value["default_provider_lineage_policy"],
            super::DEFAULT_PROVIDER_LINEAGE_POLICY
        );
        assert_eq!(value["annual_volume_policy"], super::ANNUAL_VOLUME_POLICY);
        assert!(
            super::ensure_current(Some(
                "00cd4be06b84fb85b3cbe7db34eabbec6fe6c99abf931b19f7cbdf8da837e97f"
            ))
            .is_err()
        );
        assert_eq!(value["biosphere_axis_policy"], super::BIOSPHERE_AXIS_POLICY);
        assert_eq!(value["solver_semantics"], super::SOLVER_SEMANTICS_VERSION);
        assert_eq!(value["json_number_policy"], super::JSON_NUMBER_POLICY);
        assert!(
            super::ensure_current(Some(
                "a04ab5d9c5dbc475825e5149b2ba13c835552d1d7b7435e28b5ab379e4670567"
            ))
            .is_err()
        );
        assert_ne!(
            super::fingerprint(),
            "6eeab56848fd76adc35c821825c3a0706cd5a854841f511ff50d6029ff12de36"
        );
        assert_eq!(value["lcia_selection"], crate::lcia_nonregional::POLICY);
        assert_eq!(
            value["lcia_defaults_sha256"],
            crate::calculation_evidence::sha256_bytes(crate::lcia_nonregional::DEFAULTS)
        );
        assert!(
            super::ensure_current(Some(
                "63db28fd10e93afd7902b2bce795f85c63137c7143640d272d3fa6b7a05d9586"
            ))
            .is_err()
        );
        super::ensure_current(Some(super::fingerprint())).unwrap();
        assert!(super::ensure_current(None).is_err());
        assert!(super::ensure_current(Some("other-implementation")).is_err());
    }
}
