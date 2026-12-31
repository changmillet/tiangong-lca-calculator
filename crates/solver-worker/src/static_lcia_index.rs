//! Compact, read-only derived binary index for a verified static LCIA cache bundle.
//!
//! This file accelerates local per-method lookups without modifying the canonical
//! `lcia.static_cache_bundle.v1` manifest or factor archive. Every read verifies
//! the index file against the pinned release digest (for the reviewed release bundle),
//! its internal trailer SHA-256, cryptographic bindings, and strict decoded-memory limits.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::{
    calculation_evidence::{RELEASE_BUNDLE_MANIFEST_SHA256, sha256_bytes},
    static_lcia_cache::{
        StaticLciaBundleManifest, StaticLciaDirection, StaticLciaFactor, VerifiedStaticLciaBundle,
        read_regular_file_bounded,
    },
};

pub const STATIC_CACHE_FACTOR_INDEX_PATH: &str = "lciamethods/factors.idx.v1";

/// Deterministic SHA-256 of the reviewed release bundle `1.2.5` derived `factors.idx.v1`.
pub const RELEASE_FACTOR_INDEX_SHA256: &str =
    "74a94ae62f52c924ab76038757fb2d4f083f4407164207886697d02684dbd9a3";

const MAGIC: &[u8; 8] = b"TGLCIAX1";
const FORMAT_VERSION: u32 = 1;
const MAX_INDEX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_FLOW_VERSION_BYTES: usize = 256;
const MAX_DECODED_VERSION_BYTES: u64 = 64 * 1024 * 1024;
const HEADER_BYTES: usize = 8 + 4 + 32 * 3;
const TRAILER_BYTES: usize = 32;
const DIR_ENTRY_BYTES: usize = 16 + 8 + 8;
const FACTOR_RECORD_BYTES: usize = 16 + 2 + 1 + 8;

struct IndexDirectoryEntry {
    method_id: Uuid,
    data_offset: u64,
    factor_count: u64,
}

struct ParsedIndex<'a> {
    bytes: &'a [u8],
    versions: Vec<&'a str>,
    directory: BTreeMap<Uuid, IndexDirectoryEntry>,
}

fn decode_sha256_hex(hex_str: &str, label: &str) -> anyhow::Result<[u8; 32]> {
    let decoded = hex::decode(hex_str).with_context(|| format!("invalid hex for {label}"))?;
    decoded
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid SHA-256 byte length for {label}"))
}

fn read_exact<'a>(data: &'a [u8], cursor: &mut usize, len: usize) -> anyhow::Result<&'a [u8]> {
    let end = cursor
        .checked_add(len)
        .ok_or_else(|| anyhow::anyhow!("LCIA factor index cursor overflow"))?;
    let slice = data
        .get(*cursor..end)
        .ok_or_else(|| anyhow::anyhow!("LCIA factor index truncated"))?;
    *cursor = end;
    Ok(slice)
}

fn read_u16(data: &[u8], cursor: &mut usize) -> anyhow::Result<u16> {
    let bytes: [u8; 2] = read_exact(data, cursor, 2)?.try_into()?;
    Ok(u16::from_le_bytes(bytes))
}

fn read_u32(data: &[u8], cursor: &mut usize) -> anyhow::Result<u32> {
    let bytes: [u8; 4] = read_exact(data, cursor, 4)?.try_into()?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(data: &[u8], cursor: &mut usize) -> anyhow::Result<u64> {
    let bytes: [u8; 8] = read_exact(data, cursor, 8)?.try_into()?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_uuid(data: &[u8], cursor: &mut usize) -> anyhow::Result<Uuid> {
    let bytes: [u8; 16] = read_exact(data, cursor, 16)?.try_into()?;
    Ok(Uuid::from_bytes(bytes))
}

fn index_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(STATIC_CACHE_FACTOR_INDEX_PATH)
}

fn ensure_real_directory(path: &Path, label: &str) -> anyhow::Result<()> {
    let meta =
        std::fs::symlink_metadata(path).with_context(|| format!("missing {label} directory"))?;
    ensure!(
        meta.file_type().is_dir() && !meta.file_type().is_symlink(),
        "{label} must be a real non-symlink directory"
    );
    Ok(())
}

/// Encode a fully verified static LCIA bundle into a compact derived binary index file.
#[allow(clippy::too_many_lines)]
pub fn write_static_lcia_index(
    cache_dir: &Path,
    bundle: &VerifiedStaticLciaBundle,
    manifest: &StaticLciaBundleManifest,
) -> anyhow::Result<PathBuf> {
    ensure!(
        bundle.source_evidence.bundle_manifest_sha256 == RELEASE_BUNDLE_MANIFEST_SHA256
            && bundle.source_evidence.factor_manifest_sha256 == manifest.factor_manifest_sha256,
        "LCIA factor index requires the verified release bundle"
    );

    let mut version_lookup = BTreeMap::<&str, u16>::new();
    let mut versions = Vec::<&str>::new();
    for factors in bundle.factors_by_method.values() {
        for factor in factors {
            if !version_lookup.contains_key(factor.flow_version.as_str()) {
                let idx = u16::try_from(versions.len())
                    .context("LCIA factor index flow-version table overflow")?;
                let ver = factor.flow_version.as_str();
                ensure!(
                    !ver.trim().is_empty() && ver.len() <= MAX_FLOW_VERSION_BYTES,
                    "LCIA factor index flow version invalid"
                );
                version_lookup.insert(ver, idx);
                versions.push(ver);
            }
        }
    }

    let manifest_counts = manifest
        .methods
        .iter()
        .map(|entry| (entry.method_id, entry.factor_entry_count))
        .collect::<BTreeMap<_, _>>();
    ensure!(
        bundle.factors_by_method.len() == manifest_counts.len(),
        "LCIA factor index method count mismatch"
    );

    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&decode_sha256_hex(
        &bundle.source_evidence.bundle_manifest_sha256,
        "bundle_manifest_sha256",
    )?);
    out.extend_from_slice(&decode_sha256_hex(
        &manifest.files.factors.sha256,
        "factors_gzip_sha256",
    )?);
    out.extend_from_slice(&decode_sha256_hex(
        &manifest.factor_manifest_sha256,
        "factor_manifest_sha256",
    )?);

    let version_count =
        u16::try_from(versions.len()).context("LCIA factor index version count overflow")?;
    out.extend_from_slice(&version_count.to_le_bytes());
    for ver in &versions {
        let ver_len = u16::try_from(ver.len()).context("LCIA factor version length overflow")?;
        out.extend_from_slice(&ver_len.to_le_bytes());
        out.extend_from_slice(ver.as_bytes());
    }

    let method_count = u32::try_from(bundle.factors_by_method.len())
        .context("LCIA factor index method count overflow")?;
    out.extend_from_slice(&method_count.to_le_bytes());
    let dir_start = out.len();
    let dir_bytes = usize::try_from(method_count)?
        .checked_mul(DIR_ENTRY_BYTES)
        .context("LCIA factor index directory overflow")?;
    out.resize(dir_start + dir_bytes, 0);

    for (slot, (method_id, factors)) in bundle.factors_by_method.iter().enumerate() {
        let expected_count = *manifest_counts
            .get(method_id)
            .context("LCIA factor index unmanifested method")?;
        let factor_count = u64::try_from(factors.len())?;
        ensure!(
            factor_count == expected_count,
            "LCIA factor index cardinality mismatch for {method_id}"
        );
        let data_offset = u64::try_from(out.len())?;
        let entry_pos = dir_start + slot * DIR_ENTRY_BYTES;
        out[entry_pos..entry_pos + 16].copy_from_slice(method_id.as_bytes());
        out[entry_pos + 16..entry_pos + 24].copy_from_slice(&data_offset.to_le_bytes());
        out[entry_pos + 24..entry_pos + 32].copy_from_slice(&factor_count.to_le_bytes());

        for factor in factors {
            ensure!(factor.value.is_finite(), "LCIA factor value must be finite");
            let version_idx = version_lookup[factor.flow_version.as_str()];
            let direction_byte = match factor.direction {
                StaticLciaDirection::Input => 0_u8,
                StaticLciaDirection::Output => 1_u8,
            };
            out.extend_from_slice(factor.flow_id.as_bytes());
            out.extend_from_slice(&version_idx.to_le_bytes());
            out.push(direction_byte);
            out.extend_from_slice(&factor.value.to_bits().to_le_bytes());
        }
    }

    let payload_digest: [u8; 32] = Sha256::digest(&out).into();
    out.extend_from_slice(&payload_digest);
    ensure!(
        u64::try_from(out.len())? <= MAX_INDEX_BYTES,
        "LCIA factor index exceeds size cap"
    );

    let parent = cache_dir.join("lciamethods");
    ensure_real_directory(&parent, "lciamethods")?;
    let target = index_path(cache_dir);
    if let Ok(existing) = std::fs::symlink_metadata(&target) {
        ensure!(
            existing.file_type().is_file() && !existing.file_type().is_symlink(),
            "LCIA factor index destination must be a regular non-symlink file"
        );
    }
    let mut temp = tempfile::Builder::new()
        .prefix(".factors-idx-")
        .tempfile_in(&parent)?;
    temp.write_all(&out)?;
    temp.as_file().sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = temp.as_file().metadata()?.permissions();
        perms.set_mode(0o644);
        temp.as_file().set_permissions(perms)?;
    }
    temp.persist(&target).map_err(|err| err.error)?;
    Ok(target)
}

fn read_index_bytes(cache_dir: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    let parent = cache_dir.join("lciamethods");
    match std::fs::symlink_metadata(&parent) {
        Ok(meta) => {
            ensure!(
                meta.file_type().is_dir() && !meta.file_type().is_symlink(),
                "lciamethods must be a real non-symlink directory"
            );
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let path = index_path(cache_dir);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            ensure!(
                meta.file_type().is_file() && !meta.file_type().is_symlink(),
                "LCIA factor index must be a regular non-symlink file"
            );
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    Ok(Some(read_regular_file_bounded(
        &path,
        MAX_INDEX_BYTES,
        None,
        true,
    )?))
}

#[allow(clippy::too_many_lines)]
fn parse_and_verify_index<'a>(
    bytes: &'a [u8],
    manifest_sha256: &str,
    manifest: &StaticLciaBundleManifest,
    expected_index_sha256: &str,
) -> anyhow::Result<ParsedIndex<'a>> {
    ensure!(
        u64::try_from(bytes.len())? <= MAX_INDEX_BYTES
            && bytes.len() >= HEADER_BYTES + TRAILER_BYTES + 2 + 4,
        "LCIA factor index size invalid"
    );
    // Authenticate the entire derived index file before trusting any header offset or factor.
    ensure!(
        sha256_bytes(bytes) == expected_index_sha256,
        "LCIA factor index SHA-256 mismatch"
    );
    let payload_end = bytes.len() - TRAILER_BYTES;
    let payload = &bytes[..payload_end];
    let trailer = &bytes[payload_end..];
    ensure!(
        sha256_bytes(payload) == hex::encode(trailer),
        "LCIA factor index trailer SHA-256 mismatch"
    );

    let mut cursor = 0_usize;
    ensure!(
        read_exact(payload, &mut cursor, MAGIC.len())? == MAGIC,
        "LCIA factor index magic mismatch"
    );
    ensure!(
        read_u32(payload, &mut cursor)? == FORMAT_VERSION,
        "LCIA factor index format version mismatch"
    );

    let idx_manifest_sha = read_exact(payload, &mut cursor, 32)?;
    let idx_gzip_sha = read_exact(payload, &mut cursor, 32)?;
    let idx_factor_sha = read_exact(payload, &mut cursor, 32)?;
    ensure!(
        idx_manifest_sha == decode_sha256_hex(manifest_sha256, "manifest_sha256")?
            && idx_gzip_sha == decode_sha256_hex(&manifest.files.factors.sha256, "factors_sha256")?
            && idx_factor_sha
                == decode_sha256_hex(&manifest.factor_manifest_sha256, "factor_manifest_sha256")?,
        "LCIA factor index binding mismatch"
    );

    let version_count = usize::from(read_u16(payload, &mut cursor)?);
    let mut versions = Vec::with_capacity(version_count);
    for _ in 0..version_count {
        let ver_len = usize::from(read_u16(payload, &mut cursor)?);
        ensure!(
            ver_len <= MAX_FLOW_VERSION_BYTES,
            "LCIA factor index flow version exceeds max length"
        );
        let raw = read_exact(payload, &mut cursor, ver_len)?;
        let text = std::str::from_utf8(raw).context("LCIA factor index version not UTF-8")?;
        ensure!(
            !text.trim().is_empty(),
            "LCIA factor index contains empty flow version"
        );
        versions.push(text);
    }

    let method_count = usize::try_from(read_u32(payload, &mut cursor)?)?;
    ensure!(
        method_count == manifest.methods.len(),
        "LCIA factor index method count mismatch"
    );

    let manifest_counts = manifest
        .methods
        .iter()
        .map(|entry| (entry.method_id, entry.factor_entry_count))
        .collect::<BTreeMap<_, _>>();

    let dir_end = cursor
        .checked_add(
            method_count
                .checked_mul(DIR_ENTRY_BYTES)
                .ok_or_else(|| anyhow::anyhow!("LCIA factor index directory overflow"))?,
        )
        .ok_or_else(|| anyhow::anyhow!("LCIA factor index directory overflow"))?;
    ensure!(
        dir_end <= payload.len(),
        "LCIA factor index directory truncated"
    );

    let mut directory = BTreeMap::new();
    let mut prev_id: Option<Uuid> = None;
    let mut expected_data_offset = u64::try_from(dir_end)?;
    for _ in 0..method_count {
        let method_id = read_uuid(payload, &mut cursor)?;
        let data_offset = read_u64(payload, &mut cursor)?;
        let factor_count = read_u64(payload, &mut cursor)?;
        if let Some(prev) = prev_id {
            ensure!(
                method_id > prev,
                "LCIA factor index directory unsorted or duplicate"
            );
        }
        prev_id = Some(method_id);
        let expected_count = *manifest_counts
            .get(&method_id)
            .context("LCIA factor index references unmanifested method")?;
        ensure!(
            factor_count == expected_count,
            "LCIA factor index factor count mismatch for {method_id}"
        );
        ensure!(
            data_offset == expected_data_offset,
            "LCIA factor index section offset invalid"
        );
        let section_bytes = factor_count
            .checked_mul(u64::try_from(FACTOR_RECORD_BYTES)?)
            .ok_or_else(|| anyhow::anyhow!("LCIA factor index section size overflow"))?;
        expected_data_offset = expected_data_offset
            .checked_add(section_bytes)
            .ok_or_else(|| anyhow::anyhow!("LCIA factor index section end overflow"))?;
        directory.insert(
            method_id,
            IndexDirectoryEntry {
                method_id,
                data_offset,
                factor_count,
            },
        );
    }
    ensure!(
        expected_data_offset == u64::try_from(payload.len())?,
        "LCIA factor index payload length mismatch"
    );

    Ok(ParsedIndex {
        bytes: payload,
        versions,
        directory,
    })
}

/// Validate `lciamethods/factors.idx.v1` against the pinned release index digest if present.
pub fn verify_static_lcia_index_if_present(
    cache_dir: &Path,
    manifest_sha256: &str,
    manifest: &StaticLciaBundleManifest,
) -> anyhow::Result<bool> {
    verify_static_lcia_index_with_digest(
        cache_dir,
        manifest_sha256,
        manifest,
        RELEASE_FACTOR_INDEX_SHA256,
    )
}

fn verify_static_lcia_index_with_digest(
    cache_dir: &Path,
    manifest_sha256: &str,
    manifest: &StaticLciaBundleManifest,
    expected_index_sha256: &str,
) -> anyhow::Result<bool> {
    let Some(bytes) = read_index_bytes(cache_dir)? else {
        return Ok(false);
    };
    let _parsed = parse_and_verify_index(&bytes, manifest_sha256, manifest, expected_index_sha256)?;
    Ok(true)
}

/// Load only `needed_methods` from `lciamethods/factors.idx.v1` if it exists.
///
/// Authenticates the index file against `RELEASE_FACTOR_INDEX_SHA256` before decoding any
/// requested method section. Returns `Ok(None)` when absent; fails closed on any mismatch.
pub fn try_load_methods_from_index(
    cache_dir: &Path,
    manifest_sha256: &str,
    manifest: &StaticLciaBundleManifest,
    needed_methods: &BTreeSet<Uuid>,
) -> anyhow::Result<Option<BTreeMap<Uuid, Vec<StaticLciaFactor>>>> {
    try_load_methods_from_index_with_digest(
        cache_dir,
        manifest_sha256,
        manifest,
        needed_methods,
        RELEASE_FACTOR_INDEX_SHA256,
    )
}

fn try_load_methods_from_index_with_digest(
    cache_dir: &Path,
    manifest_sha256: &str,
    manifest: &StaticLciaBundleManifest,
    needed_methods: &BTreeSet<Uuid>,
    expected_index_sha256: &str,
) -> anyhow::Result<Option<BTreeMap<Uuid, Vec<StaticLciaFactor>>>> {
    let Some(bytes) = read_index_bytes(cache_dir)? else {
        return Ok(None);
    };
    let parsed = parse_and_verify_index(&bytes, manifest_sha256, manifest, expected_index_sha256)?;
    let mut factors_by_method = BTreeMap::new();
    let mut decoded_version_bytes = 0_u64;
    for method_id in needed_methods {
        let entry = parsed
            .directory
            .get(method_id)
            .with_context(|| format!("LCIA method {method_id} missing from index"))?;
        let mut cursor = usize::try_from(entry.data_offset)?;
        let count = usize::try_from(entry.factor_count)?;
        let mut factors = Vec::with_capacity(count);
        for _ in 0..count {
            let flow_id = read_uuid(parsed.bytes, &mut cursor)?;
            let version_idx = usize::from(read_u16(parsed.bytes, &mut cursor)?);
            let version_str = *parsed
                .versions
                .get(version_idx)
                .context("LCIA factor index version index out of bounds")?;
            decoded_version_bytes = decoded_version_bytes
                .checked_add(u64::try_from(version_str.len())?)
                .ok_or_else(|| anyhow::anyhow!("LCIA factor index decoded version overflow"))?;
            ensure!(
                decoded_version_bytes <= MAX_DECODED_VERSION_BYTES,
                "LCIA factor index decoded version memory budget exceeded"
            );
            let direction = match read_exact(parsed.bytes, &mut cursor, 1)?[0] {
                0 => StaticLciaDirection::Input,
                1 => StaticLciaDirection::Output,
                _ => anyhow::bail!("LCIA factor index direction invalid"),
            };
            let bits = read_u64(parsed.bytes, &mut cursor)?;
            let value = f64::from_bits(bits);
            ensure!(value.is_finite(), "LCIA factor index value must be finite");
            factors.push(StaticLciaFactor {
                flow_id,
                flow_version: version_str.to_owned(),
                direction,
                value,
            });
        }
        factors_by_method.insert(entry.method_id, factors);
    }
    Ok(Some(factors_by_method))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calculation_evidence::LcaMethodFactorSourceSnapshot;
    use crate::static_lcia_cache::{
        StaticLciaBundleFile, StaticLciaBundleFiles, StaticLciaMethod,
        StaticLciaMethodManifestEntry,
    };
    use serde_json::json;

    #[allow(clippy::too_many_lines)]
    fn sample_bundle_and_manifest() -> (VerifiedStaticLciaBundle, StaticLciaBundleManifest) {
        let method_a = Uuid::parse_str("01500b74-7ffb-463e-9bd4-72f17c2263ff").expect("a");
        let method_b = Uuid::parse_str("6209b35f-9447-40b5-b68c-a1099e3674a0").expect("b");
        let flow_a = Uuid::parse_str("47921e60-2827-4b38-95f6-8152c6f03f8c").expect("fa");
        let flow_b = Uuid::parse_str("29059f2a-6556-11dd-ad8b-0800200c9a66").expect("fb");
        let factor_sha = "1".repeat(64);
        let gzip_sha = "2".repeat(64);
        let list_sha = "3".repeat(64);
        let manifest = StaticLciaBundleManifest {
            schema_version: "lcia.static_cache_bundle.v1".to_owned(),
            source_kind: "static_cache_bundle".to_owned(),
            bundle_version: "test".to_owned(),
            source_snapshot_sha256: "4".repeat(64),
            method_manifest_sha256: "5".repeat(64),
            method_identity_manifest_sha256: "6".repeat(64),
            factor_manifest_sha256: factor_sha.clone(),
            hash_algorithm: "sha256".to_owned(),
            canonicalization: "sorted_object_keys_preserve_array_order.v1".to_owned(),
            method_membership_status: "consistent_with_verified_aliases".to_owned(),
            release_ready: true,
            files: StaticLciaBundleFiles {
                list: StaticLciaBundleFile {
                    path: "list.json".to_owned(),
                    media_type: "application/json".to_owned(),
                    byte_size: 10,
                    sha256: list_sha,
                    decompressed_sha256: None,
                    canonical_sha256: None,
                    decompressed_byte_size: None,
                },
                factors: StaticLciaBundleFile {
                    path: "flow_factors.json.gz".to_owned(),
                    media_type: "application/gzip".to_owned(),
                    byte_size: 10,
                    sha256: gzip_sha,
                    decompressed_sha256: Some("7".repeat(64)),
                    canonical_sha256: Some(factor_sha.clone()),
                    decompressed_byte_size: Some(20),
                },
            },
            identity_aliases: vec![],
            methods: vec![
                StaticLciaMethodManifestEntry {
                    method_id: method_a,
                    method_version: "01.00.000".to_owned(),
                    artifact_locator_id: method_a,
                    artifact_filename: "a.json.gz".to_owned(),
                    factor_entry_count: 2,
                    unique_flow_direction_key_count: 2,
                    duplicate_entry_count: 0,
                },
                StaticLciaMethodManifestEntry {
                    method_id: method_b,
                    method_version: "01.00.000".to_owned(),
                    artifact_locator_id: method_b,
                    artifact_filename: "b.json.gz".to_owned(),
                    factor_entry_count: 1,
                    unique_flow_direction_key_count: 1,
                    duplicate_entry_count: 0,
                },
            ],
            source_snapshot_hash_input: json!({}),
            factor_index_summary: None,
        };
        let mut factors_by_method = BTreeMap::new();
        factors_by_method.insert(
            method_a,
            vec![
                StaticLciaFactor {
                    flow_id: flow_a,
                    flow_version: "01.00.000".to_owned(),
                    direction: StaticLciaDirection::Output,
                    value: 1.5,
                },
                StaticLciaFactor {
                    flow_id: flow_b,
                    flow_version: "03.00.004".to_owned(),
                    direction: StaticLciaDirection::Input,
                    value: -0.25,
                },
            ],
        );
        factors_by_method.insert(
            method_b,
            vec![StaticLciaFactor {
                flow_id: flow_a,
                flow_version: "03.00.004".to_owned(),
                direction: StaticLciaDirection::Output,
                value: 42.0,
            }],
        );
        let bundle = VerifiedStaticLciaBundle::from_test_parts(
            LcaMethodFactorSourceSnapshot {
                schema_version: "lca.method_factor_source.snapshot.v2".to_owned(),
                source_kind: "static_cache_bundle".to_owned(),
                bundle_manifest_path: "lciamethods/cache_manifest.json".to_owned(),
                bundle_manifest_sha256: RELEASE_BUNDLE_MANIFEST_SHA256.to_owned(),
                bundle_version: "test".to_owned(),
                source_snapshot_sha256: "4".repeat(64),
                method_manifest_sha256: "5".repeat(64),
                factor_manifest_sha256: factor_sha,
                method_identity_manifest_sha256: "6".repeat(64),
                method_count: 2,
            },
            vec![
                StaticLciaMethod {
                    method_id: method_a,
                    method_version: "01.00.000".to_owned(),
                    artifact_locator_id: method_a,
                    artifact_filename: "a.json.gz".to_owned(),
                    name: "A".to_owned(),
                    unit: "kg".to_owned(),
                },
                StaticLciaMethod {
                    method_id: method_b,
                    method_version: "01.00.000".to_owned(),
                    artifact_locator_id: method_b,
                    artifact_filename: "b.json.gz".to_owned(),
                    name: "B".to_owned(),
                    unit: "kg".to_owned(),
                },
            ],
            factors_by_method,
            true,
        );
        (bundle, manifest)
    }

    #[test]
    fn round_trips_subset_and_returns_none_when_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("lciamethods")).expect("mkdir");
        let (bundle, manifest) = sample_bundle_and_manifest();
        let method_b = manifest.methods[1].method_id;

        assert!(
            try_load_methods_from_index(
                dir.path(),
                RELEASE_BUNDLE_MANIFEST_SHA256,
                &manifest,
                &BTreeSet::from([method_b]),
            )
            .expect("absent ok")
            .is_none()
        );
        assert!(
            !verify_static_lcia_index_if_present(
                dir.path(),
                RELEASE_BUNDLE_MANIFEST_SHA256,
                &manifest,
            )
            .expect("absent check")
        );

        let path = write_static_lcia_index(dir.path(), &bundle, &manifest).expect("write index");
        assert!(path.is_file());
        let expected_sha = sha256_bytes(&std::fs::read(&path).expect("read index"));
        assert!(
            verify_static_lcia_index_with_digest(
                dir.path(),
                RELEASE_BUNDLE_MANIFEST_SHA256,
                &manifest,
                &expected_sha,
            )
            .expect("present check")
        );
        let loaded = try_load_methods_from_index_with_digest(
            dir.path(),
            RELEASE_BUNDLE_MANIFEST_SHA256,
            &manifest,
            &BTreeSet::from([method_b]),
            &expected_sha,
        )
        .expect("load ok")
        .expect("index present");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[&method_b], bundle.factors_by_method[&method_b]);
    }

    #[test]
    fn rejects_re_signed_modified_factor_and_binding_drift() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("lciamethods")).expect("mkdir");
        let (bundle, mut manifest) = sample_bundle_and_manifest();
        let method_a = manifest.methods[0].method_id;
        let path = write_static_lcia_index(dir.path(), &bundle, &manifest).expect("write index");
        let original = std::fs::read(&path).expect("read");
        let expected_sha = sha256_bytes(&original);

        // Tamper a finite factor value AND re-sign the internal trailer:
        // pinned expected_index_sha256 MUST still reject it.
        let mut modified = original.clone();
        let payload_len = modified.len() - TRAILER_BYTES;
        let val_offset = payload_len - 3 * FACTOR_RECORD_BYTES + 16 + 2 + 1;
        modified[val_offset..val_offset + 8].copy_from_slice(&999.0_f64.to_bits().to_le_bytes());
        let digest: [u8; 32] = Sha256::digest(&modified[..payload_len]).into();
        modified[payload_len..].copy_from_slice(&digest);
        std::fs::write(&path, &modified).expect("write modified");
        let err = try_load_methods_from_index_with_digest(
            dir.path(),
            RELEASE_BUNDLE_MANIFEST_SHA256,
            &manifest,
            &BTreeSet::from([method_a]),
            &expected_sha,
        )
        .expect_err("re-signed factor must fail pinned digest");
        assert!(err.to_string().contains("SHA-256"));

        // Corrupt direction byte and pass matching outer digest to ensure structural checks fire.
        let mut bad_dir = original.clone();
        let dir_offset = payload_len - 3 * FACTOR_RECORD_BYTES + 16 + 2;
        bad_dir[dir_offset] = 9;
        let digest: [u8; 32] = Sha256::digest(&bad_dir[..payload_len]).into();
        bad_dir[payload_len..].copy_from_slice(&digest);
        let bad_dir_sha = sha256_bytes(&bad_dir);
        std::fs::write(&path, &bad_dir).expect("write bad dir");
        let err = try_load_methods_from_index_with_digest(
            dir.path(),
            RELEASE_BUNDLE_MANIFEST_SHA256,
            &manifest,
            &BTreeSet::from([method_a]),
            &bad_dir_sha,
        )
        .expect_err("invalid direction must fail");
        assert!(err.to_string().contains("direction"));

        // Corrupt float value to NaN and pass matching outer digest.
        let mut bad_nan = original.clone();
        bad_nan[val_offset..val_offset + 8].copy_from_slice(&f64::NAN.to_bits().to_le_bytes());
        let digest: [u8; 32] = Sha256::digest(&bad_nan[..payload_len]).into();
        bad_nan[payload_len..].copy_from_slice(&digest);
        let bad_nan_sha = sha256_bytes(&bad_nan);
        std::fs::write(&path, &bad_nan).expect("write bad nan");
        let err = try_load_methods_from_index_with_digest(
            dir.path(),
            RELEASE_BUNDLE_MANIFEST_SHA256,
            &manifest,
            &BTreeSet::from([method_a]),
            &bad_nan_sha,
        )
        .expect_err("NaN must fail");
        assert!(err.to_string().contains("finite"));

        // Restore valid file and mismatch manifest binding.
        std::fs::write(&path, &original).expect("restore");
        manifest.files.factors.sha256 = "9".repeat(64);
        let err = verify_static_lcia_index_with_digest(
            dir.path(),
            RELEASE_BUNDLE_MANIFEST_SHA256,
            &manifest,
            &expected_sha,
        )
        .expect_err("binding mismatch must fail");
        assert!(err.to_string().contains("binding"));
    }
}
