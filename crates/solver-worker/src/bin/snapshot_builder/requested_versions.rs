//! Exact foreground admission is not implicit provider admission.
use super::{
    ProcessRow, RequestRootAuthorization, RequestRootProcess, ResolvedRootRow,
    ValidatedPublicOwnerDraftScope, ensure_resolved_root_is_eligible, normalize_request_roots,
    stable_json_sha256,
};
use anyhow::{Result, ensure};
use solver_worker::pgbouncer_sqlx::{self as sqlx, PgPool, Row};
use solver_worker::snapshot_artifacts::RequestedRootSupplement;
use std::collections::BTreeMap;

pub(super) const EXACT_ROOTS_SQL: &str = r#"
SELECT p.id, btrim(p.version::text) AS version, p.model_id,
       btrim(p.model_version::text) AS model_version, p.user_id,
       p.state_code, p.team_id, p.review_id, p.modified_at, p.json
FROM public.processes p
INNER JOIN unnest($1::uuid[], $2::text[]) AS requested(id, version)
  ON requested.id = p.id AND requested.version = btrim(p.version::text)
WHERE p.json ? 'processDataSet'
  AND ((p.state_code = 100 AND p.state_code = ANY($3))
       OR (p.state_code = 20 AND $7::boolean AND p.state_code = ANY($3))
       OR (p.user_id = $4 AND p.state_code = 0
           AND (NOT $5 OR p.team_id IS NULL)
           AND (NOT $6 OR p.review_id IS NULL)))
ORDER BY p.id, btrim(p.version::text)
"#;

pub(super) fn unique_root_versions(roots: &[RequestRootProcess]) -> Result<()> {
    let mut by_id = BTreeMap::new();
    for root in roots {
        if let Some(version) = by_id.insert(root.process_id, root.process_version.as_str()) {
            ensure!(
                version == root.process_version,
                "request_root_multiple_versions_unsupported: {} has multiple explicit revisions",
                root.process_id
            );
        }
    }
    Ok(())
}

pub(super) fn unique_axis(processes: &[ProcessRow]) -> Result<()> {
    let mut by_id = BTreeMap::new();
    for row in processes {
        if let Some(previous) = by_id.insert(row.id, &row.version) {
            anyhow::bail!(
                "request_root_version_background_conflict: actual numerical axis repeats UUID {} at {} and {}; no revision was substituted",
                row.id,
                previous,
                row.version
            );
        }
    }
    Ok(())
}

fn missing_roots(
    candidates: &[ProcessRow],
    roots: &[RequestRootProcess],
) -> BTreeMap<uuid::Uuid, RequestRootProcess> {
    let mut missing = normalize_request_roots(roots)
        .into_iter()
        .map(|r| (r.process_id, r))
        .collect::<BTreeMap<_, _>>();
    for row in candidates {
        if missing
            .get(&row.id)
            .is_some_and(|r| r.process_version == row.version)
        {
            missing.remove(&row.id);
        }
    }
    missing
}

pub(super) fn append_supplements(
    candidates: &mut Vec<ProcessRow>,
    roots: &[RequestRootProcess],
    rows: Vec<ProcessRow>,
    authorization: RequestRootAuthorization,
) -> Result<Vec<RequestedRootSupplement>> {
    unique_root_versions(roots)?;
    let missing = missing_roots(candidates, roots);
    let mut fetched = BTreeMap::new();
    for row in rows {
        let key = row.id;
        ensure!(
            missing
                .get(&key)
                .is_some_and(|root| root.process_version == row.version)
                && fetched.insert(key, row).is_none(),
            "request_root_source_identity_ambiguous_or_unrelated"
        );
    }
    let mut evidence = Vec::new();
    // Validate the complete response before changing the candidate vector.
    for (key, root) in &missing {
        let row=fetched.get(key).ok_or_else(||anyhow::anyhow!(
            "request_root_not_in_authorized_source_scope: {root}; exact source missing, hidden or changed"))?;
        ensure_resolved_root_is_eligible(
            root,
            Some(&ResolvedRootRow {
                user_id: row.user_id,
                state_code: Some(row.state_code),
                team_id: row.team_id,
                review_id: row.review_id,
            }),
            authorization,
        )?;
        ensure!(
            row.json.get("processDataSet").is_some(),
            "request_root_source_shape_invalid: {root}"
        );
        evidence.push(RequestedRootSupplement {
            process_id: row.id,
            process_version: row.version.clone(),
            source_json_sha256: stable_json_sha256(&row.json)?,
        });
    }
    for mut row in fetched.into_values() {
        row.implicit_provider_eligible = false;
        candidates.push(row);
    }
    candidates.sort_by(|a, b| a.id.cmp(&b.id).then(a.version.cmp(&b.version)));
    Ok(evidence)
}

fn allowed_source_states(
    original: &[i32],
    versioned_scope: bool,
    authorization: RequestRootAuthorization,
) -> Vec<i32> {
    let mut states = original
        .iter()
        .copied()
        .filter(|state| {
            *state == solver_worker::NUMERIC_ELIGIBLE_PUBLIC_PROCESS_STATE
                || (*state == solver_worker::REVIEW_IN_PROGRESS_PROCESS_STATE
                    && !versioned_scope
                    && authorization.allow_review_diagnostic)
        })
        .collect::<Vec<_>>();
    states.sort_unstable();
    states.dedup();
    states
}

pub(super) async fn load_supplements(
    pool: &PgPool,
    candidates: &mut Vec<ProcessRow>,
    roots: &[RequestRootProcess],
    state_codes: &[i32],
    scope: Option<&ValidatedPublicOwnerDraftScope>,
    authorization: RequestRootAuthorization,
) -> Result<Vec<RequestedRootSupplement>> {
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    unique_root_versions(roots)?;
    let missing = missing_roots(candidates, roots)
        .into_values()
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let ids = missing.iter().map(|r| r.process_id).collect::<Vec<_>>();
    let versions = missing
        .iter()
        .map(|r| r.process_version.clone())
        .collect::<Vec<_>>();
    let states = allowed_source_states(state_codes, scope.is_some(), authorization);
    let actor = authorization.scope_actor;
    let unassigned = authorization.include_user_unassigned_only;
    let review_free = authorization.include_user_review_free_only;
    let review_diagnostic = scope.is_none() && authorization.allow_review_diagnostic;
    let raw = sqlx::query(EXACT_ROOTS_SQL)
        .bind(&ids)
        .bind(&versions)
        .bind(&states)
        .bind(actor)
        .bind(unassigned)
        .bind(review_free)
        .bind(review_diagnostic)
        .fetch_all(pool)
        .await?;
    let rows = raw
        .into_iter()
        .map(|r| {
            Ok(ProcessRow {
                implicit_provider_eligible: false,
                id: r.try_get("id")?,
                version: r.try_get::<String, _>("version")?,
                model_id: r.try_get("model_id")?,
                model_version: r.try_get("model_version")?,
                user_id: r.try_get("user_id")?,
                state_code: r.try_get("state_code")?,
                team_id: r.try_get("team_id")?,
                review_id: r.try_get("review_id")?,
                modified_at: r.try_get("modified_at")?,
                json: r.try_get("json")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    append_supplements(candidates, roots, rows, authorization)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;
    fn row(id: u128, version: &str, state: i32, owner: Option<Uuid>) -> ProcessRow {
        ProcessRow {
            implicit_provider_eligible: true,
            id: Uuid::from_u128(id),
            version: version.to_owned(),
            model_id: None,
            model_version: None,
            user_id: owner,
            state_code: state,
            team_id: None,
            review_id: None,
            modified_at: None,
            json: json!({"processDataSet":{"syntheticRevision":version}}),
        }
    }
    fn auth(actor: Option<Uuid>) -> RequestRootAuthorization {
        RequestRootAuthorization {
            scope_actor: actor,
            include_user_unassigned_only: true,
            include_user_review_free_only: true,
            allow_review_diagnostic: false,
        }
    }
    fn root(version: &str) -> RequestRootProcess {
        RequestRootProcess::new(Uuid::from_u128(302), version)
    }
    #[test]
    fn exact_supplement_keeps_original_source_and_default_background() {
        let actor = Uuid::from_u128(303);
        let latest = row(302, "01.00.002", 0, Some(actor));
        let old = row(302, "01.00.001", 100, None);
        let original = old.json.clone();
        let mut candidates = vec![latest.clone()];
        let evidence = append_supplements(
            &mut candidates,
            &[root("01.00.001")],
            vec![old],
            auth(Some(actor)),
        )
        .unwrap();
        assert_eq!(candidates.len(), 2);
        let historical = candidates
            .iter()
            .find(|r| r.version == "01.00.001")
            .unwrap();
        assert_eq!(historical.json, original);
        assert!(!historical.implicit_provider_eligible);
        assert!(
            candidates
                .iter()
                .find(|r| r.version == latest.version)
                .unwrap()
                .implicit_provider_eligible
        );
        assert_eq!(
            evidence[0].source_json_sha256,
            stable_json_sha256(&original).unwrap()
        );
        assert!(
            unique_axis(&candidates)
                .unwrap_err()
                .to_string()
                .contains("background_conflict")
        );
    }
    #[test]
    fn supplemental_queries_keep_transaction_pooler_compatibility() {
        let query = sqlx::query(EXACT_ROOTS_SQL);
        assert!(!sqlx::Execute::persistent(&query));
    }

    #[test]
    fn legacy_state_lists_cannot_grant_draft_review_or_result_scope() {
        let mut context = auth(None);
        assert_eq!(
            allowed_source_states(&[0, 20, 100, 120, 130], false, context),
            vec![100]
        );
        context.allow_review_diagnostic = true;
        assert_eq!(
            allowed_source_states(&[0, 20, 100, 120, 130], false, context),
            vec![20, 100]
        );
        assert_eq!(
            allowed_source_states(&[0, 20, 100, 120, 130], true, context),
            vec![100]
        );
    }

    #[test]
    fn existing_roots_have_no_new_record_or_role_change() {
        let mut candidates = vec![row(302, "01.00.001", 100, None)];
        let evidence = append_supplements(
            &mut candidates,
            &[root("01.00.001"), root("01.00.001")],
            vec![],
            auth(None),
        )
        .unwrap();
        assert_eq!(evidence, [] as [RequestedRootSupplement; 0]);
        assert!(candidates[0].implicit_provider_eligible);
    }
    #[test]
    fn ambiguous_missing_or_unrelated_sources_never_change_candidates() {
        for rows in [
            vec![],
            vec![row(304, "01.00.001", 100, None)],
            vec![
                row(302, "01.00.001", 100, None),
                row(302, "01.00.001", 100, None),
            ],
        ] {
            let mut candidates = vec![row(302, "01.00.002", 100, None)];
            assert!(
                append_supplements(&mut candidates, &[root("01.00.001")], rows, auth(None))
                    .is_err()
            );
            assert_eq!(candidates.len(), 1);
            assert!(candidates[0].implicit_provider_eligible);
        }
        assert!(unique_root_versions(&[root("01.00.001"), root("01.00.002")]).is_err());
    }
    #[test]
    fn root_supplement_is_not_authorization_for_a_hidden_or_ineligible_revision() {
        let actor = Uuid::from_u128(303);
        for (state, owner) in [
            (0, None),
            (0, Some(Uuid::from_u128(304))),
            (20, Some(actor)),
            (120, None),
            (130, None),
            (-1, None),
        ] {
            let mut candidates = Vec::new();
            assert!(
                append_supplements(
                    &mut candidates,
                    &[root("01.00.001")],
                    vec![row(302, "01.00.001", state, owner)],
                    auth(Some(actor))
                )
                .is_err()
            );
            assert!(candidates.is_empty());
        }
        for (team, review) in [(true, false), (false, true)] {
            let mut restricted = row(302, "01.00.001", 0, Some(actor));
            restricted.team_id = team.then_some(Uuid::from_u128(305));
            restricted.review_id = review.then_some(Uuid::from_u128(306));
            let mut candidates = Vec::new();
            assert!(
                append_supplements(
                    &mut candidates,
                    &[root("01.00.001")],
                    vec![restricted],
                    auth(Some(actor))
                )
                .is_err()
            );
            assert!(candidates.is_empty());
        }
        let mut own = Vec::new();
        append_supplements(
            &mut own,
            &[root("01.00.001")],
            vec![row(302, "01.00.001", 0, Some(actor))],
            auth(Some(actor)),
        )
        .unwrap();
        assert!(!own[0].implicit_provider_eligible);
    }
}

#[cfg(test)]
#[path = "requested_versions_database.rs"]
pub(super) mod database_tests;
