//! Historical containers must be closed byte artifacts before any dataset is read.
use crate::snapshot_artifacts::{
    SnapshotBuildConfig, SnapshotCoverageReport, SnapshotLinkedArtifact,
};
use anyhow::{Result, ensure};
use hdf5::{File, LinkType, dataset::Layout, filters::Filter};
use serde::Deserialize;
use serde_json::Value;
use std::{fs, path::Path};

const MAX_ENVELOPE_BYTES: usize = 256 * 1024 * 1024;
fn bytes(file: &File, name: &str, max: usize) -> Result<Vec<u8>> {
    let dataset = file.dataset(name)?;
    let properties = dataset.create_plist()?;
    ensure!(
        properties.get_external()?.is_empty(),
        "historical_hdf_external_storage"
    );
    ensure!(
        matches!(
            properties.get_layout()?,
            Layout::Compact | Layout::Contiguous | Layout::Chunked
        ),
        "historical_hdf_virtual_storage"
    );
    ensure!(
        properties
            .get_filters()?
            .iter()
            .all(|filter| matches!(filter, Filter::Deflate(0..=9) | Filter::Fletcher32)),
        "historical_hdf_filter"
    );
    ensure!(
        dataset.ndim() == 1
            && dataset.size() > 0
            && dataset.size() <= max
            && dataset.dtype()?.is::<u8>(),
        "historical_hdf_dataset_shape"
    );
    Ok(dataset.read_raw::<u8>()?)
}
/// Verify link metadata without following a soft or external target.
pub(super) fn envelope(raw: &[u8], private_root: &Path, expected_format: &str) -> Result<Value> {
    let spool = tempfile::Builder::new()
        .prefix("bound-historical-hdf-")
        .tempfile_in(private_root)?;
    fs::write(spool.path(), raw)?;
    let file = File::open(spool.path())?;
    let links = file.iter_visit_default(Vec::new(), |_, name, info, links| {
        links.push((name.to_owned(), info.link_type));
        true
    })?;
    ensure!(
        links.iter().all(|(name, kind)| *kind == LinkType::Hard
            && ["schema_version", "format", "envelope_json"].contains(&name.as_str())),
        "historical_hdf_external_or_noncanonical_link"
    );
    ensure!(
        ["schema_version", "format", "envelope_json"]
            .iter()
            .all(|name| links.iter().any(|(n, _)| n == name)),
        "historical_hdf_required_dataset"
    );
    // Check every dataset's representation before reading any payload bytes.
    ensure!(
        bytes(&file, "schema_version", 1)? == [1],
        "historical_hdf_schema"
    );
    ensure!(
        bytes(&file, "format", 128)? == expected_format.as_bytes(),
        "historical_hdf_format"
    );
    let value: Value = serde_json::from_slice(&bytes(&file, "envelope_json", MAX_ENVELOPE_BYTES)?)?;
    ensure!(
        value["format"] == expected_format,
        "historical_hdf_envelope_format"
    );
    Ok(value)
}
#[derive(Deserialize)]
pub(super) struct HistoricalModel {
    pub version: u8,
    pub format: String,
    pub snapshot_id: uuid::Uuid,
    pub config: SnapshotBuildConfig,
    pub coverage: SnapshotCoverageReport,
    pub payload: solver_core::ModelSparseData,
    pub release_evidence_artifact: Option<SnapshotLinkedArtifact>,
}
pub(super) fn snapshot(raw: &[u8], root: &Path) -> Result<HistoricalModel> {
    let value = envelope(
        raw,
        root,
        crate::snapshot_artifacts::SNAPSHOT_ARTIFACT_FORMAT,
    )?;
    let snapshot: HistoricalModel = serde_json::from_value(value)?;
    ensure!(
        snapshot.version == 1
            && snapshot.format == crate::snapshot_artifacts::SNAPSHOT_ARTIFACT_FORMAT,
        "historical_snapshot_schema"
    );
    Ok(snapshot)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn headers(file: &File) {
        file.new_dataset_builder()
            .with_data(&[1_u8])
            .create("schema_version")
            .unwrap();
        file.new_dataset_builder()
            .with_data(b"hdf5:v1")
            .create("format")
            .unwrap();
    }
    fn read(path: &Path, root: &Path) -> Result<Value> {
        envelope(&fs::read(path)?, root, "hdf5:v1")
    }
    #[test]
    fn canonical_local_bytes_work_and_external_or_soft_links_never_follow() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.h5");
        {
            let f = File::create(&target).unwrap();
            f.new_dataset_builder()
                .with_data(br#"{"format":"hdf5:v1","payload":{"h":[5]}}"#)
                .create("envelope_json")
                .unwrap();
        }
        for external in [true, false] {
            let path = dir
                .path()
                .join(if external { "external.h5" } else { "soft.h5" });
            {
                let f = File::create(&path).unwrap();
                headers(&f);
                if external {
                    f.link_external(target.to_str().unwrap(), "envelope_json", "envelope_json")
                        .unwrap();
                } else {
                    f.link_soft("/format", "envelope_json").unwrap();
                }
            }
            let before = fs::read(&path).unwrap();
            assert!(read(&path, dir.path()).is_err());
            fs::remove_file(&target).ok();
            assert_eq!(before, fs::read(&path).unwrap());
            assert!(read(&path, dir.path()).is_err());
        }
        let good = dir.path().join("good.h5");
        {
            let f = File::create(&good).unwrap();
            headers(&f);
            f.new_dataset_builder()
                .with_data(br#"{"format":"hdf5:v1","payload":{"h":[5]}}"#)
                .create("envelope_json")
                .unwrap();
        }
        assert_eq!(read(&good, dir.path()).unwrap()["payload"]["h"][0], 5);
    }
    #[test]
    fn hard_link_external_storage_and_oversized_or_wrong_shape_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let external = dir.path().join("external-raw.h5");
        {
            let f = File::create(&external).unwrap();
            headers(&f);
            f.new_dataset::<u8>()
                .shape(16)
                .external(dir.path().join("never-open.raw").to_str().unwrap(), 0, 16)
                .create("envelope_json")
                .unwrap();
        }
        assert!(read(&external, dir.path()).is_err());
        let large = dir.path().join("large.h5");
        {
            let f = File::create(&large).unwrap();
            headers(&f);
            f.new_dataset::<u8>()
                .shape(MAX_ENVELOPE_BYTES + 1)
                .chunk(1024)
                .create("envelope_json")
                .unwrap();
        }
        assert!(read(&large, dir.path()).is_err());
        let shape = dir.path().join("shape.h5");
        {
            let f = File::create(&shape).unwrap();
            headers(&f);
            f.new_dataset::<u8>()
                .shape((2, 2))
                .create("envelope_json")
                .unwrap();
        }
        assert!(read(&shape, dir.path()).is_err());
    }
}
