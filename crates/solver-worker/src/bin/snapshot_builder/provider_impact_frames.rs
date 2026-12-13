//! Transport v2 for large, frozen, matrix-only inspections. No paths are read from the input.

use super::{
    Baseline, INPUT_SCHEMA, Input, MAX_DOCUMENTS, MAX_INPUT_BYTES, MAX_REPORT_BYTES, file_sha256,
    sha256_bytes, validate_contract, validate_input,
};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;

const MAGIC: &[u8] = b"\"worker.provider-impact.input.v2\"\n";
pub(super) const REPORT_SCHEMA: &str = "worker.provider-impact.report.v2";
const MAX_RECORD: usize = 8 * 1024 * 1024;
const MAX_FRAMED_INPUT: u64 = 512 * 1024 * 1024;
const MAX_PAYLOAD: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    mode: String,
    expected_worker_sha256: String,
    baseline_sha256: String,
    document_count: usize,
    model_count: usize,
    overlay_count: usize,
}

struct Records<R> {
    reader: R,
    digest: Sha256,
    baseline: Sha256,
    buffer: Vec<u8>,
    remaining: u64,
}

impl<R: BufRead> Records<R> {
    fn read<T: DeserializeOwned>(&mut self, frozen: bool) -> anyhow::Result<T> {
        let bytes = &mut self.buffer;
        bytes.clear();
        self.reader
            .by_ref()
            .take(self.remaining.min(MAX_RECORD as u64 + 1))
            .read_until(b'\n', bytes)?;
        ensure!(
            bytes.len() <= MAX_RECORD && bytes.last() == Some(&b'\n') && !bytes.contains(&b'\r'),
            "missing, oversized or unterminated provider-impact record"
        );
        self.remaining -= bytes.len() as u64;
        self.digest.update(&*bytes);
        if frozen {
            self.baseline.update(&*bytes);
        }
        serde_json::from_slice(bytes).context("invalid provider-impact record")
    }
}

fn read_large(reader: impl BufRead, expected: &str, worker: &str) -> anyhow::Result<Input> {
    let mut records = Records {
        reader,
        digest: Sha256::new().chain_update(MAGIC),
        baseline: Sha256::new(),
        buffer: Vec::new(),
        remaining: MAX_FRAMED_INPUT - MAGIC.len() as u64,
    };
    let header: Header = records.read(false)?;
    ensure!(
        header.document_count > 0
            && header.document_count <= MAX_DOCUMENTS
            && header.model_count <= MAX_DOCUMENTS - header.document_count
            && header.overlay_count <= MAX_DOCUMENTS,
        "invalid frozen section counts"
    );
    ensure!(
        header.mode == "matrix_only" && header.expected_worker_sha256 == worker,
        "unexpected provider-impact mode or executable"
    );
    let mut baseline: Baseline = records.read(true)?;
    ensure!(
        baseline.documents.is_empty() && baseline.models.is_empty(),
        "framed baseline must not embed documents or models"
    );
    for _ in 0..header.document_count {
        baseline.documents.push(records.read(true)?);
    }
    for _ in 0..header.model_count {
        baseline.models.push(records.read(true)?);
    }
    let baseline_hash = hex::encode(records.baseline.finalize_reset());
    let mut overlays = Vec::with_capacity(header.overlay_count);
    for _ in 0..header.overlay_count {
        overlays.push(records.read(false)?);
    }
    ensure!(
        records.reader.fill_buf()?.is_empty(),
        "unexpected trailing provider-impact data"
    );
    ensure!(
        hex::encode(records.digest.finalize()) == expected,
        "provider-impact input file hash drift"
    );
    // Only the wire format changed. Apply the same native policy and all v1 visibility checks.
    validate_contract(
        Input {
            schema_version: INPUT_SCHEMA.into(),
            mode: header.mode,
            expected_worker_sha256: header.expected_worker_sha256,
            baseline_sha256: header.baseline_sha256,
            baseline,
            overlays,
        },
        worker,
        &baseline_hash,
    )
}

pub(super) fn load(path: &Path, expected: &str) -> anyhow::Result<(Input, String, bool)> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_FRAMED_INPUT,
        "invalid provider-impact input size or type"
    );
    let mut reader = BufReader::new(file);
    let worker = file_sha256(&std::env::current_exe()?)?;
    let mut prefix = [0u8; MAGIC.len()];
    if meta.len() >= MAGIC.len() as u64 {
        reader.read_exact(&mut prefix)?;
        if prefix == MAGIC {
            return Ok((read_large(reader, expected, &worker)?, worker, true));
        }
        reader.rewind()?;
    }
    let mut bytes = Vec::new();
    reader.take(MAX_INPUT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_INPUT_BYTES,
        "provider-impact input exceeds 64 MiB"
    );
    ensure!(
        sha256_bytes(&bytes) == expected,
        "provider-impact input file hash drift"
    );
    Ok((
        validate_input(serde_json::from_slice(&bytes)?, &worker)?,
        worker,
        false,
    ))
}

struct LimitedWriter {
    file: File,
    digest: Sha256,
    size: u64,
    limit: u64,
}

impl Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.limit - self.size {
            return Err(io::Error::other(
                "provider-impact evidence exceeds its bound",
            ));
        }
        let n = self.file.write(bytes)?;
        self.digest.update(&bytes[..n]);
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

pub(super) struct Payload(BufWriter<LimitedWriter>);
impl Payload {
    pub(super) fn new(parent: &Path) -> anyhow::Result<Self> {
        Ok(Self(BufWriter::with_capacity(
            64 * 1024,
            LimitedWriter {
                file: tempfile::tempfile_in(parent)?,
                digest: Sha256::new(),
                size: 0,
                limit: MAX_PAYLOAD,
            },
        )))
    }

    pub(super) fn line(&mut self, value: &impl Serialize) -> anyhow::Result<()> {
        serde_json::to_writer(&mut self.0, value)?;
        self.0.write_all(b"\n")?;
        Ok(())
    }

    pub(super) fn binding(&mut self) -> anyhow::Result<(u64, String)> {
        self.0.flush()?;
        let inner = self.0.get_ref();
        Ok((inner.size, hex::encode(inner.digest.clone().finalize())))
    }
}

pub(super) fn publish(path: &Path, summary: &[u8], payload: Option<Payload>) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .context("report requires an output directory")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    if let Some(payload) = payload {
        ensure!(
            summary.len() < MAX_RECORD,
            "provider-impact v2 summary exceeds its bound"
        );
        temp.write_all(summary)?;
        temp.write_all(b"\n")?;
        let mut body = payload
            .0
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        body.file.rewind()?;
        ensure!(
            io::copy(&mut body.file, &mut temp)? == body.size,
            "incomplete provider-impact payload"
        );
    } else {
        ensure!(
            summary.len() <= MAX_REPORT_BYTES,
            "provider-impact report exceeds 128 MiB"
        );
        temp.write_all(summary)?;
    }
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_stop_the_record_and_payload_before_publication() {
        let mut records = Records {
            reader: &b"true\n"[..],
            digest: Sha256::new(),
            baseline: Sha256::new(),
            buffer: Vec::new(),
            remaining: 4,
        };
        assert!(records.read::<bool>(true).is_err());
        let mut w = LimitedWriter {
            file: tempfile::tempfile().unwrap(),
            digest: Sha256::new(),
            size: 0,
            limit: 3,
        };
        w.write_all(b"abc").unwrap();
        assert!(w.write_all(b"d").is_err());
        assert_eq!(w.size, 3);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("output");
        assert!(
            publish(
                &target,
                &vec![0; MAX_RECORD],
                Some(Payload::new(dir.path()).unwrap())
            )
            .is_err()
        );
        assert!(!target.exists());
    }
}
