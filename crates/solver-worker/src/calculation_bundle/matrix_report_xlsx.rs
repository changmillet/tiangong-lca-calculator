//! A read-only projection of frozen Calculation Bundle evidence.
//! The workbook directory defines tab order independently of ZIP member order.
use std::{
    collections::{BTreeMap, HashMap, btree_map::Entry},
    fs::File,
    io::{self, BufReader, BufWriter, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::{Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use super::{
    CalculationBundleManifest, LciaRecord, LocalCalculationBundleArtifact, ReleaseImpact,
    ReleaseProcessRecord, SnapshotCoverageReport, TechnosphereRecord, artifacts_of_kind,
    ensure_finite, exports::MAX_FILE_BYTES, impact_lookup, portal_process_geography,
    require_record_count, visit_gzip_ndjson, xlsx_column_name, xml_escape,
};
use crate::resource::CancellationToken;

pub const MATRIX_2D_MAX_PROCESSES: usize = 10_000;
pub const MAX_PROVIDER_DETAIL_ROWS: usize = 100_000;
const MAX_MATRIX_2D_NONZEROS: usize = 20_000_000;
const MAX_ORDINARY_BUFFER_BYTES: usize = 128 * 1024 * 1024;
const MAX_COLUMNS: usize = 16_384;
const MAX_ROWS: usize = 1_048_576;
const ROW_STAGE: &str = "calculation_export_matrix_report_xlsx_row";
const TABS: [&str; 8] = [
    "01_计算总览",
    "02_参与计算过程",
    "03_风险与缺口告警",
    "04_Provider链接依据",
    "05_二维技术矩阵A",
    "06_二维Leontief_I-A",
    "07_解矩阵X说明",
    "08_LCIA结果H",
];

type Artifact = LocalCalculationBundleArtifact;
type Edge = TechnosphereRecord<String>;
type SparseRows = Vec<BTreeMap<usize, f64>>;
type Archive = ZipWriter<LimitedWriter<File>>;

struct LimitedWriter<W> {
    inner: W,
    max_bytes: u64,
}

impl<W: Write + Seek> Write for LimitedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // ZIP patches earlier headers. Bound the end offset, not cumulative writes.
        if buf.len() as u64 > self.max_bytes.saturating_sub(self.inner.stream_position()?) {
            return Err(io::Error::other(format!(
                "compressed matrix report exceeds {} byte limit",
                self.max_bytes
            )));
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for LimitedWriter<W> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[derive(Clone, Copy)]
struct Limits {
    matrix_processes: usize,
    detail_rows: usize,
    matrix_nonzeros: usize,
    ordinary_bytes: usize,
    file_bytes: u64,
}

const REPORT_LIMITS: Limits = Limits {
    matrix_processes: MATRIX_2D_MAX_PROCESSES,
    detail_rows: MAX_PROVIDER_DETAIL_ROWS,
    matrix_nonzeros: MAX_MATRIX_2D_NONZEROS,
    ordinary_bytes: MAX_ORDINARY_BUFFER_BYTES,
    file_bytes: MAX_FILE_BYTES,
};

pub(super) fn write_matrix_report_xlsx(
    path: &Path,
    manifest: &CalculationBundleManifest,
    artifacts: &[Artifact],
    processes: &[ReleaseProcessRecord],
    cancellation: &CancellationToken,
) -> Result<()> {
    write_matrix_report_xlsx_with_limits(
        path,
        manifest,
        artifacts,
        processes,
        cancellation,
        REPORT_LIMITS,
    )
}

fn write_matrix_report_xlsx_with_limits(
    path: &Path,
    manifest: &CalculationBundleManifest,
    artifacts: &[Artifact],
    processes: &[ReleaseProcessRecord],
    cancellation: &CancellationToken,
    limits: Limits,
) -> Result<()> {
    cancellation.check("calculation_export_matrix_report_xlsx_start")?;
    let n = processes.len();
    ensure!(
        n > 0 && n == manifest.snapshot.process_count,
        "missing or invalid process_axis"
    );
    ensure!(n <= MAX_ROWS - 3, "process axis exceeds Excel row limit");
    let mut zip = ZipWriter::new(LimitedWriter {
        inner: File::create(path)?,
        max_bytes: limits.file_bytes,
    });
    write_package(&mut zip)?;
    let edges = artifacts_of_kind(artifacts, "technosphere_edges");
    let total = edges.iter().try_fold(0_u64, |sum, a| {
        sum.checked_add(a.metadata.record_count)
            .ok_or_else(|| anyhow::anyhow!("edge count overflow"))
    })?;
    let report = Report {
        processes,
        labels: process_labels(artifacts, processes, cancellation)?,
        coverage: load_coverage(artifacts)?,
        limits: Limits {
            matrix_processes: limits.matrix_processes.min(MAX_COLUMNS - 1),
            detail_rows: limits.detail_rows.min(MAX_ROWS - 2),
            ..limits
        },
        edge_count: (!edges.is_empty()).then_some(usize::try_from(total)?),
        cancellation,
    };

    // Stream the provider sheet first. Every edge contributes to A, including those
    // outside the detail sample. No matrix is allocated for oversized snapshots.
    let rows = report.providers(&mut zip, &edges)?;
    let a_nnz = report
        .coverage
        .as_ref()
        .map(|c| c.matrix_scale.a_nnz)
        .or_else(|| {
            rows.as_ref()
                .map(|rows| rows.iter().map(BTreeMap::len).sum::<usize>())
                .and_then(|nnz| i64::try_from(nnz).ok())
        });
    report.matrix(&mut zip, rows.as_deref(), a_nnz, false)?;
    report.matrix(&mut zip, rows.as_deref(), a_nnz, true)?;
    drop(rows);
    report.process_axis(&mut zip)?;
    report.diagnostics(&mut zip)?;
    report.solution_note(&mut zip, a_nnz)?;
    let scores = report.results(&mut zip, artifacts, &manifest.snapshot)?;
    report.overview(&mut zip, manifest, a_nnz, scores)?;
    cancellation.check("calculation_export_matrix_report_xlsx_finish")?;
    zip.finish()?;
    Ok(())
}

struct Report<'a> {
    processes: &'a [ReleaseProcessRecord],
    labels: Vec<Label>,
    coverage: Option<SnapshotCoverageReport>,
    limits: Limits,
    edge_count: Option<usize>,
    cancellation: &'a CancellationToken,
}

#[derive(Default)]
struct Label {
    name: String,
    location: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Coverage {
    snapshot_coverage: SnapshotCoverageReport,
}

fn load_coverage(artifacts: &[Artifact]) -> Result<Option<SnapshotCoverageReport>> {
    let files = artifacts_of_kind(artifacts, "coverage");
    ensure!(files.len() <= 1, "duplicate coverage artifact");
    files
        .first()
        .map(|file| {
            require_record_count(file, 1)?;
            let evidence: Coverage =
                serde_json::from_reader(BufReader::new(File::open(&file.local_path)?))?;
            Ok(evidence.snapshot_coverage)
        })
        .transpose()
}

fn visit<T: DeserializeOwned>(
    files: &[&Artifact],
    cancellation: &CancellationToken,
    mut accept: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    for file in files {
        let observed = visit_gzip_ndjson(&file.local_path, |row| {
            cancellation.check(ROW_STAGE)?;
            accept(row)
        })?;
        require_record_count(file, observed)?;
    }
    Ok(())
}

fn preferred_text(value: &Value) -> Option<&str> {
    let variants = value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
    variants
        .iter()
        .filter_map(|item| {
            let text = item
                .as_str()
                .or_else(|| item["#text"].as_str())
                .or_else(|| item["value"].as_str())?
                .trim();
            let lang = item["@xml:lang"]
                .as_str()
                .or_else(|| item["@lang"].as_str())
                .unwrap_or("");
            let priority = if lang.eq_ignore_ascii_case("zh") {
                0
            } else if lang.eq_ignore_ascii_case("en") {
                1
            } else {
                2
            };
            (!text.is_empty()).then_some((priority, text))
        })
        .min_by_key(|(priority, _)| *priority)
        .map(|(_, text)| text)
}

fn process_labels(
    artifacts: &[Artifact],
    processes: &[ReleaseProcessRecord],
    cancellation: &CancellationToken,
) -> Result<Vec<Label>> {
    // Index only exact axis revisions. Each source document dies with its NDJSON line.
    let mut labels = Vec::with_capacity(processes.len());
    let mut seen = vec![false; processes.len()];
    let mut axis = HashMap::with_capacity(processes.len());
    for (i, process) in processes.iter().enumerate() {
        cancellation.check(ROW_STAGE)?;
        let root = &process.root_process;
        ensure!(
            process.process_index == i
                && !root.version.trim().is_empty()
                && !process
                    .quantitative_reference
                    .flow
                    .version
                    .trim()
                    .is_empty()
                && axis.insert((root.id, root.version.as_str()), i).is_none(),
            "invalid process_axis revision at {i}"
        );
        labels.push(Label::default());
    }
    visit(
        &artifacts_of_kind(artifacts, "source_closure"),
        cancellation,
        |row: Value| {
            if row["datasetType"] != "process" {
                return Ok(());
            }
            let id = row["uuid"].as_str().and_then(|id| Uuid::parse_str(id).ok());
            let version = row["version"].as_str();
            let doc = &row["document"];
            let dataset = &doc["processDataSet"];
            let info = &dataset["processInformation"]["dataSetInformation"];
            if let Some(uuid) = info.get("common:UUID") {
                ensure!(
                    id.is_some() && uuid.as_str().and_then(|s| Uuid::parse_str(s).ok()) == id,
                    "source_closure process UUID mismatch"
                );
            }
            if let Some(embedded) = dataset["administrativeInformation"]["publicationAndOwnership"]
                .get("common:dataSetVersion")
            {
                ensure!(
                    version.is_some() && embedded.as_str() == version,
                    "source_closure process version mismatch"
                );
            }
            let Some(&i) = id.zip(version).and_then(|key| axis.get(&key)) else {
                return Ok(());
            };
            ensure!(!seen[i], "duplicate source_closure process revision");
            seen[i] = true;
            let name = &info["name"];
            labels[i] = Label {
                name: [
                    "baseName",
                    "treatmentStandardsRoutes",
                    "mixAndLocationTypes",
                ]
                .into_iter()
                .filter_map(|key| preferred_text(&name[key]))
                .collect::<Vec<_>>()
                .join(" · "),
                location: portal_process_geography(doc).unwrap_or_default(),
            };
            Ok(())
        },
    )?;
    Ok(labels)
}

const NAVY: &str = "1B365D";
const BLUE: &str = "2B4C7E";
const ICE: &str = "E8F0FE";
const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PACKAGE_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

fn start_part(zip: &mut Archive, name: &str) -> Result<()> {
    zip.start_file(
        name,
        SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(true),
    )?;
    zip.write_all(br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#)?;
    Ok(())
}

fn write_package(zip: &mut Archive) -> Result<()> {
    start_part(zip, "[Content_Types].xml")?;
    zip.write_all(br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>"#)?;
    for n in 1..=TABS.len() {
        write!(
            zip,
            r#"<Override PartName="/xl/worksheets/sheet{n}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#
        )?;
    }
    zip.write_all(b"</Types>")?;
    start_part(zip, "_rels/.rels")?;
    write!(
        zip,
        r#"<Relationships xmlns="{PACKAGE_REL}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
    )?;
    start_part(zip, "xl/workbook.xml")?;
    write!(
        zip,
        r#"<workbook xmlns="{MAIN}" xmlns:r="{REL}"><bookViews><workbookView/></bookViews><sheets>"#
    )?;
    for (i, name) in TABS.iter().enumerate() {
        let n = i + 1;
        write!(zip, r#"<sheet name="{name}" sheetId="{n}" r:id="rId{n}"/>"#)?;
    }
    zip.write_all(b"</sheets></workbook>")?;
    start_part(zip, "xl/_rels/workbook.xml.rels")?;
    write!(zip, r#"<Relationships xmlns="{PACKAGE_REL}">"#)?;
    for n in 1..=TABS.len() {
        write!(
            zip,
            r#"<Relationship Id="rId{n}" Type="{REL}/worksheet" Target="worksheets/sheet{n}.xml"/>"#
        )?;
    }
    write!(
        zip,
        r#"<Relationship Id="rIdStyles" Type="{REL}/styles" Target="styles.xml"/></Relationships>"#
    )?;
    start_part(zip, "xl/styles.xml")?;
    write_styles(zip)
}

#[derive(Clone, Copy)]
enum Style {
    Normal,
    Title,
    Subtitle,
    Header,
    Section,
    RowLabel,
    Stripe,
    CardLabel,
    CardValue,
    CardRate,
    CardSub,
    MatDiag,
    Green,
    Amber,
    Gray,
    Count,
    Decimal,
    Scientific,
    Percent,
    ScientificStripe,
    Code,
    Note,
}

fn write_styles(zip: &mut Archive) -> Result<()> {
    write!(
        zip,
        r##"<styleSheet xmlns="{MAIN}"><numFmts count="4">
<numFmt numFmtId="164" formatCode="#,##0"/><numFmt numFmtId="165" formatCode="0.0000"/>
<numFmt numFmtId="166" formatCode="0.000E+00"/><numFmt numFmtId="167" formatCode="0.00%"/>
</numFmts>"##
    )?;
    let fonts = [
        (10, "263C56", false),
        (18, "FFFFFF", true),
        (11, "D9E7FF", false),
        (10, "FFFFFF", true),
        (10, NAVY, true),
        (16, NAVY, true),
        (10, "137333", true),
        (10, "B06000", true),
        (10, "5F6368", true),
        (9, "526986", false),
    ];
    write!(zip, r#"<fonts count="{}">"#, fonts.len())?;
    for (size, rgb, bold) in fonts {
        let weight = if bold { "<b/>" } else { "" };
        write!(
            zip,
            r#"<font>{weight}<sz val="{size}"/><color rgb="FF{rgb}"/><name val="Microsoft YaHei"/></font>"#
        )?;
    }
    let fills = [
        NAVY, BLUE, ICE, "F9FBFD", "EDF4FF", "E6F4EA", "FEF7E0", "F1F3F4",
    ];
    write!(
        zip,
        r#"</fonts><fills count="{}"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill>"#,
        fills.len() + 2
    )?;
    for rgb in fills {
        write!(
            zip,
            r#"<fill><patternFill patternType="solid"><fgColor rgb="FF{rgb}"/><bgColor indexed="64"/></patternFill></fill>"#
        )?;
    }
    zip.write_all(br#"</fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>"#)?;
    // Style, font, fill, number format, horizontal alignment, wrap.
    let styles = [
        (Style::Normal, 0, 0, 0, "general", 0),
        (Style::Title, 1, 2, 0, "left", 1),
        (Style::Subtitle, 2, 2, 0, "left", 1),
        (Style::Header, 3, 3, 0, "center", 1),
        (Style::Section, 4, 4, 0, "left", 1),
        (Style::RowLabel, 4, 4, 0, "left", 0),
        (Style::Stripe, 0, 5, 0, "general", 0),
        (Style::CardLabel, 4, 4, 0, "center", 1),
        (Style::CardValue, 5, 6, 164, "center", 0),
        (Style::CardRate, 5, 6, 167, "center", 0),
        (Style::CardSub, 9, 5, 0, "center", 1),
        (Style::MatDiag, 4, 6, 166, "right", 0),
        (Style::Green, 6, 7, 0, "center", 1),
        (Style::Amber, 7, 8, 0, "center", 1),
        (Style::Gray, 8, 9, 0, "center", 1),
        (Style::Count, 0, 0, 164, "right", 0),
        (Style::Decimal, 0, 0, 165, "right", 0),
        (Style::Scientific, 0, 0, 166, "right", 0),
        (Style::Percent, 0, 0, 167, "right", 0),
        (Style::ScientificStripe, 0, 5, 166, "right", 0),
        (Style::Code, 9, 4, 0, "center", 1),
        (Style::Note, 0, 5, 0, "left", 1),
    ];
    write!(zip, r#"<cellXfs count="{}">"#, styles.len())?;
    for (id, (style, font, fill, fmt, align, wrap)) in styles.into_iter().enumerate() {
        debug_assert_eq!(id, style as usize);
        write!(
            zip,
            r#"<xf numFmtId="{fmt}" fontId="{font}" fillId="{fill}" borderId="0" xfId="0" applyNumberFormat="1" applyFont="1" applyFill="1" applyAlignment="1"><alignment horizontal="{align}" vertical="center" wrapText="{wrap}"/></xf>"#
        )?;
    }
    zip.write_all(br#"</cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#)?;
    Ok(())
}

// An underscore starting an Excel escape must itself be encoded as a literal.
fn escape_xstring(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    let mut start = 0;
    for (i, _) in text.match_indices("_x") {
        if let Some(seq) = text.as_bytes().get(i..i + 7)
            && seq[6] == b'_'
            && seq[2..6].iter().all(u8::is_ascii_hexdigit)
        {
            escaped.push_str(&text[start..i]);
            escaped.push_str("_x005F_");
            start = i + 1;
        }
    }
    escaped.push_str(&text[start..]);
    escaped
}

/// Only the current output buffer and the few merged banner ranges are retained.
struct Sheet<'a> {
    out: BufWriter<&'a mut Archive>,
    row: usize,
    merged: Vec<String>,
    columns: Vec<String>,
    cancellation: &'a CancellationToken,
}

impl<'a> Sheet<'a> {
    fn new(
        zip: &'a mut Archive,
        cancellation: &'a CancellationToken,
        n: usize,
        color: &str,
        widths: &[u16],
        freeze: (usize, usize),
    ) -> Result<Self> {
        start_part(zip, &format!("xl/worksheets/sheet{n}.xml"))?;
        let mut out = BufWriter::with_capacity(64 * 1024, zip);
        write!(
            out,
            r#"<worksheet xmlns="{MAIN}"><sheetPr><tabColor rgb="FF{color}"/></sheetPr><sheetViews><sheetView workbookViewId="0" showGridLines="0">"#
        )?;
        let (x, y) = freeze;
        if y != 0 {
            let pane = if x == 0 { "bottomLeft" } else { "bottomRight" };
            let cell = format!("{}{}", xlsx_column_name(x), y + 1);
            write!(
                out,
                r#"<pane xSplit="{x}" ySplit="{y}" topLeftCell="{cell}" activePane="{pane}" state="frozen"/><selection pane="{pane}" activeCell="{cell}" sqref="{cell}"/>"#
            )?;
        }
        out.write_all(b"</sheetView></sheetViews><cols>")?;
        let mut start = 1;
        for group in widths.chunk_by(|a, b| a == b) {
            let end = start + group.len() - 1;
            write!(
                out,
                r#"<col min="{start}" max="{end}" width="{}" customWidth="1"/>"#,
                group[0]
            )?;
            start = end + 1;
        }
        out.write_all(b"</cols><sheetData>")?;
        Ok(Self {
            out,
            row: 0,
            merged: Vec::new(),
            columns: (0..widths.len()).map(xlsx_column_name).collect(),
            cancellation,
        })
    }

    fn row(&mut self, height: u16) -> Result<()> {
        self.cancellation.check(ROW_STAGE)?;
        if self.row > 0 {
            self.out.write_all(b"</row>")?;
        }
        self.row += 1;
        ensure!(
            self.row <= MAX_ROWS,
            "matrix report exceeds Excel row limit"
        );
        write!(
            self.out,
            r#"<row r="{}" ht="{height}" customHeight="1">"#,
            self.row
        )?;
        Ok(())
    }

    fn text(&mut self, col: usize, style: Style, text: &str) -> Result<()> {
        let mut clean: String = text.chars().filter(|&c| {
            matches!(c, '\t' | '\n' | '\r' | ' '..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
        }).collect();
        if clean.contains('\r') {
            clean = clean.replace("\r\n", "\n").replace('\r', "\n");
        }
        ensure!(
            clean.encode_utf16().count() <= 32_767,
            "Excel cell text exceeds 32767 characters"
        );
        if clean.contains("_x") {
            clean = escape_xstring(&clean);
        }
        write!(
            self.out,
            r#"<c r="{}{}" s="{}" t="inlineStr"><is><t xml:space="preserve">{}</t></is></c>"#,
            self.columns[col],
            self.row,
            style as usize,
            xml_escape(&clean)
        )?;
        Ok(())
    }

    fn numeric(&mut self, col: usize, style: Style, value: impl std::fmt::Display) -> Result<()> {
        write!(
            self.out,
            r#"<c r="{}{}" s="{}"><v>{value}</v></c>"#,
            self.columns[col], self.row, style as usize
        )?;
        Ok(())
    }

    fn number(&mut self, col: usize, style: Style, value: f64) -> Result<()> {
        ensure_finite(value, "matrix report cell")?;
        self.numeric(col, style, if value == 0.0 { 0.0 } else { value })
    }

    fn merge(&mut self, first: usize, last: usize) {
        if first < last {
            self.merged.push(format!(
                "{}{}:{}{}",
                xlsx_column_name(first),
                self.row,
                xlsx_column_name(last),
                self.row
            ));
        }
    }

    fn bar(&mut self, last: usize, height: u16, style: Style, text: &str) -> Result<()> {
        self.row(height)?;
        self.merge(0, last);
        self.text(0, style, text)
    }

    fn header(&mut self, labels: &[&str]) -> Result<()> {
        self.row(32)?;
        self.texts(0, Style::Header, labels)
    }

    fn texts(&mut self, start: usize, style: Style, labels: &[&str]) -> Result<()> {
        for (i, label) in labels.iter().enumerate() {
            self.text(start + i, style, label)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.out.write_all(b"</row></sheetData>")?;
        if !self.merged.is_empty() {
            write!(self.out, r#"<mergeCells count="{}">"#, self.merged.len())?;
            for range in self.merged {
                write!(self.out, r#"<mergeCell ref="{range}"/>"#)?;
            }
            self.out.write_all(b"</mergeCells>")?;
        }
        self.out.write_all(b"</worksheet>")?;
        self.out.flush()?;
        Ok(())
    }
}

fn stripe(i: usize) -> (Style, Style) {
    if i.is_multiple_of(2) {
        (Style::Normal, Style::Scientific)
    } else {
        (Style::Stripe, Style::ScientificStripe)
    }
}

fn grouped(n: usize) -> String {
    if n < 1_000 {
        n.to_string()
    } else {
        format!("{},{:03}", grouped(n / 1_000), n % 1_000)
    }
}

fn add_requirement(
    row: &mut BTreeMap<usize, f64>,
    edge: &Edge,
    remaining: &mut usize,
) -> Result<()> {
    let value = match row.entry(edge.dependent_process_index) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            ensure!(
                *remaining > 0,
                "matrix report exceeds distinct coordinate limit"
            );
            *remaining -= 1;
            entry.insert(0.0)
        }
    };
    *value += edge.activity_requirement;
    ensure_finite(*value, "technosphere aggregate")
}

// Charge the vector allocation up front, then each retained string allocation.
// Once an edge doesn't fit, keep the ordinary sample a prefix of the input.
struct OrdinaryEdges {
    edges: Vec<Edge>,
    remaining_bytes: Option<usize>,
}

impl OrdinaryEdges {
    fn new(slots: usize, bytes: usize) -> Self {
        let edges = Vec::with_capacity(slots.min(bytes / size_of::<Edge>()));
        let remaining_bytes = bytes.checked_sub(edges.capacity() * size_of::<Edge>());
        Self {
            edges,
            remaining_bytes,
        }
    }

    fn push(&mut self, edge: Edge) {
        if self.edges.len() == self.edges.capacity() || self.remaining_bytes.is_none() {
            return;
        }
        let bytes = edge.residual_exchange_internal_id.capacity()
            + edge.balancing_reference_exchange_internal_id.capacity()
            + edge.flow.version.capacity()
            + edge.location.as_ref().map_or(0, String::capacity);
        self.remaining_bytes = self.remaining_bytes.and_then(|n| n.checked_sub(bytes));
        if self.remaining_bytes.is_some() {
            self.edges.push(edge);
        }
    }
}

impl Report<'_> {
    fn process_axis(&self, zip: &mut Archive) -> Result<()> {
        let mut sheet = Sheet::new(
            zip,
            self.cancellation,
            2,
            BLUE,
            &[10, 12, 40, 19, 50, 15, 40, 20, 14, 16, 18],
            (2, 2),
        )?;
        sheet.bar(10, 36, Style::Title, "参与计算过程   /   过程与定量参考")?;
        sheet.header(&[
            "索引",
            "代号",
            "process_id (UUID)",
            "process_version",
            "process_name",
            "location",
            "ref_flow_id (UUID)",
            "ref_flow_version",
            "direction",
            "unit",
            "mean_amount",
        ])?;
        for (i, p) in self.processes.iter().enumerate() {
            let reference = &p.quantitative_reference;
            let (style, number) = stripe(i);
            sheet.row(21)?;
            sheet.numeric(0, Style::CardSub, i)?;
            sheet.texts(
                1,
                style,
                &[
                    &format!("P{i:04}"),
                    &p.root_process.id.to_string(),
                    &p.root_process.version,
                    &self.labels[i].name,
                    &self.labels[i].location,
                    &reference.flow.id.to_string(),
                    &reference.flow.version,
                    &reference.direction,
                    &reference.reference_unit,
                ],
            )?;
            sheet.number(10, number, reference.mean_amount)?;
        }
        sheet.finish()
    }

    fn providers(&self, zip: &mut Archive, files: &[&Artifact]) -> Result<Option<SparseRows>> {
        let mut sheet = Sheet::new(
            zip,
            self.cancellation,
            4,
            BLUE,
            &[
                10, 40, 17, 42, 40, 15, 25, 40, 17, 42, 29, 19, 24, 24, 24, 15,
            ],
            (1, 2),
        )?;
        let total = self.edge_count.unwrap_or_default();
        let detail_limit = self.limits.detail_rows;
        let sampled = total > detail_limit;
        if sampled {
            sheet.bar(5, 42, Style::Amber, &format!(
                "Provider 链接依据   ·   共 {total} 条，最多展示 {detail_limit} 条，优先列出多供应方分配。完整链接见 Audit 导出 graph/technosphere-*.ndjson.gz。"))?;
        } else if self.edge_count.is_none() {
            sheet.bar(5, 36, Style::Gray, "此 Bundle 未提供技术圈链接明细。")?;
        } else {
            sheet.bar(
                15,
                36,
                Style::Title,
                &format!("Provider 链接依据   /   全部 {total} 条链接"),
            )?;
        }
        sheet.header(&[
            "序号",
            "consumer_process_id",
            "consumer_ver",
            "consumer_name",
            "flow_id",
            "flow_ver",
            "residual_exchange_id",
            "provider_id",
            "provider_ver",
            "provider_name",
            "balancing_ref_exchange_id",
            "routing_weight",
            "residual_coefficient",
            "reference_coefficient",
            "activity_requirement",
            "location",
        ])?;
        let n = self.processes.len();
        let mut rows = (n <= self.limits.matrix_processes && self.edge_count.is_some())
            .then(|| vec![BTreeMap::new(); n]);
        let mut remaining = self.limits.matrix_nonzeros;
        // When truncated, emit splits immediately. Only ordinary candidates for the
        // remaining slots are buffered, in canonical shard/line order.
        let mut ordinary = OrdinaryEdges::new(
            if sampled { detail_limit } else { 0 },
            self.limits.ordinary_bytes,
        );
        let mut shown = 0;
        visit(files, self.cancellation, |edge: Edge| {
            let (i, j) = (edge.balancing_process_index, edge.dependent_process_index);
            ensure!(i < n && j < n, "technosphere edge outside process axis");
            ensure_finite(edge.routing_weight, "technosphere routing_weight")?;
            if let Some(rows) = &mut rows {
                add_requirement(&mut rows[i], &edge, &mut remaining)?;
            }
            if shown < detail_limit {
                #[allow(clippy::float_cmp)] // Only an exact unit weight is unsplit.
                if !sampled || edge.routing_weight != 1.0 {
                    self.provider_row(&mut sheet, shown, &edge)?;
                    shown += 1;
                    ordinary.edges.truncate(detail_limit - shown);
                } else if ordinary.edges.len() < detail_limit - shown {
                    ordinary.push(edge);
                }
            }
            Ok(())
        })?;
        for (offset, edge) in ordinary.edges.iter().enumerate() {
            self.provider_row(&mut sheet, shown + offset, edge)?;
        }
        sheet.finish()?;
        if let Some(rows) = &mut rows {
            for row in rows {
                self.cancellation.check(ROW_STAGE)?;
                row.retain(|_, value| *value != 0.0);
            }
        }
        Ok(rows)
    }

    fn provider_row(&self, sheet: &mut Sheet<'_>, index: usize, edge: &Edge) -> Result<()> {
        let (i, j) = (edge.balancing_process_index, edge.dependent_process_index);
        let supplier = &self.processes[i].root_process;
        let consumer = &self.processes[j].root_process;
        let (style, number) = stripe(index);
        sheet.row(21)?;
        sheet.numeric(0, Style::CardSub, index + 1)?;
        sheet.texts(
            1,
            style,
            &[
                &consumer.id.to_string(),
                &consumer.version,
                &self.labels[j].name,
                &edge.flow.id.to_string(),
                &edge.flow.version,
                &edge.residual_exchange_internal_id,
                &supplier.id.to_string(),
                &supplier.version,
                &self.labels[i].name,
                &edge.balancing_reference_exchange_internal_id,
            ],
        )?;
        for (offset, value) in [
            edge.routing_weight,
            edge.residual_coefficient,
            edge.reference_coefficient,
            edge.activity_requirement,
        ]
        .into_iter()
        .enumerate()
        {
            sheet.number(11 + offset, number, value)?;
        }
        sheet.text(15, style, edge.location.as_deref().unwrap_or_default())
    }

    fn matrix(
        &self,
        zip: &mut Archive,
        rows: Option<&[BTreeMap<usize, f64>]>,
        a_nnz: Option<i64>,
        leontief: bool,
    ) -> Result<()> {
        let (tab, name) = if leontief {
            (6, "Leontief 矩阵 M = I − A")
        } else {
            (5, "技术矩阵 A")
        };
        let n = self.processes.len();
        let Some(rows) = rows else {
            let mut sheet =
                Sheet::new(zip, self.cancellation, tab, BLUE, &[36, 23, 23, 23], (0, 0))?;
            sheet.bar(3, 38, Style::Title, name)?;
            let reason = if n > self.limits.matrix_processes {
                format!(
                    "N = {n}，超过二维矩阵上限 {}，已跳过。",
                    grouped(self.limits.matrix_processes)
                )
            } else {
                "未提供技术圈分片，无法还原二维矩阵。".to_owned()
            };
            sheet.bar(3, 32, Style::Amber, &reason)?;
            sheet.matrix_counts(n, a_nnz)?;
            sheet.field(
                "matrix_2d_max_processes",
                Field::Count(i64::try_from(self.limits.matrix_processes)?),
            )?;
            sheet.bar(
                3,
                42,
                Style::Section,
                "完整技术圈链接请查阅 Audit 导出中的 graph/technosphere-*.ndjson.gz。",
            )?;
            return sheet.finish();
        };
        let mut widths = vec![17; n + 1];
        widths[0] = 42;
        let mut sheet = Sheet::new(zip, self.cancellation, tab, BLUE, &widths, (1, 2))?;
        let note = if leontief {
            "对角线为 1 − aᵢᵢ，非对角线为 −aᵢⱼ，空白为零。"
        } else {
            "同一坐标的需求量相加，零值留空。"
        };
        sheet.bar(
            n,
            46,
            Style::Section,
            &format!("{name}   ·   {n} × {n} 稀疏方阵   /   行为供应方 i，列为消费方 j。{note}"),
        )?;
        sheet.row(26)?;
        sheet.text(0, Style::Header, "供应 i \\ 消费 j")?;
        for i in 0..n {
            sheet.text(i + 1, Style::Header, &format!("P{i:04}"))?;
        }
        for (i, row) in rows.iter().enumerate() {
            sheet.row(20)?;
            let name = &self.labels[i].name;
            sheet.text(0, Style::RowLabel, format!("P{i:04} {name}").trim_end())?;
            if leontief {
                for (&j, &value) in row.range(..i) {
                    sheet.number(j + 1, Style::Scientific, -value)?;
                }
                sheet.number(
                    i + 1,
                    Style::MatDiag,
                    1.0 - row.get(&i).copied().unwrap_or_default(),
                )?;
                for (&j, &value) in row.range(i + 1..) {
                    sheet.number(j + 1, Style::Scientific, -value)?;
                }
            } else {
                for (&j, &value) in row {
                    sheet.number(j + 1, Style::Scientific, value)?;
                }
            }
        }
        sheet.finish()
    }
}

#[derive(Clone, Copy)]
enum Field<'a> {
    Text(&'a str),
    Count(i64),
    Decimal(f64),
    Percent(f64),
    Unknown,
}

impl Sheet<'_> {
    fn field(&mut self, key: &str, value: Field<'_>) -> Result<()> {
        self.row(22)?;
        self.text(0, Style::RowLabel, key)?;
        match value {
            Field::Text(s) => {
                self.merge(1, 3);
                self.text(1, Style::Normal, s)
            }
            Field::Count(n) => self.numeric(1, Style::Count, n),
            Field::Decimal(v) => self.number(1, Style::Decimal, v),
            Field::Percent(v) => self.number(1, Style::Percent, v),
            Field::Unknown => self.text(1, Style::Gray, "未提供"),
        }
    }

    fn matrix_counts(&mut self, n: usize, a_nnz: Option<i64>) -> Result<()> {
        self.field("process_count (N)", Field::Count(i64::try_from(n)?))?;
        self.field("a_nnz", a_nnz.map_or(Field::Unknown, Field::Count))
    }
}

impl Report<'_> {
    fn overview(
        &self,
        zip: &mut Archive,
        manifest: &CalculationBundleManifest,
        a_nnz: Option<i64>,
        scores: &str,
    ) -> Result<()> {
        let mut sheet = Sheet::new(zip, self.cancellation, 1, NAVY, &[36, 35, 36, 35], (0, 2))?;
        let limit = grouped(self.limits.matrix_processes);
        sheet.bar(3, 42, Style::Title, "计算总览   /   生命周期评价矩阵报告")?;
        sheet.bar(3, 30, Style::Subtitle, &format!(
            "仅展示冻结数据与纯数值，无 Excel 公式。N ≤ {limit} 时按稀疏方式展开 A 和 I − A，空白矩阵元素为零。"))?;
        self.cards(&mut sheet, a_nnz)?;
        sheet.bar(3, 28, Style::Section, "01   /   不可变计算元数据")?;
        let snapshot = &manifest.snapshot;
        let solver = &manifest.solver;
        let calculation_id = manifest.calculation_id.to_string();
        let snapshot_id = snapshot.id.to_string();
        for (key, text) in [
            ("calculation_id", calculation_id.as_str()),
            ("snapshot_id", &snapshot_id),
            ("snapshot_sha256", &snapshot.sha256),
            ("bundle_content_hash", &manifest.bundle_content_hash),
            ("coverage_mode", &manifest.scope.coverage_mode),
            (
                "provider_rule",
                solver["providerPolicy"]["rule"]
                    .as_str()
                    .unwrap_or("未提供"),
            ),
            (
                "allocation_semantics",
                solver["allocationPolicy"]["semanticsVersion"]
                    .as_str()
                    .unwrap_or("未提供"),
            ),
            (
                "link_semantics",
                solver["linkPolicy"]["semanticsVersion"]
                    .as_str()
                    .unwrap_or("未提供"),
            ),
        ] {
            sheet.field(key, Field::Text(text))?;
        }
        let scale = self.coverage.as_ref().map(|c| &c.matrix_scale);
        sheet.field(
            "process_count",
            Field::Count(i64::try_from(snapshot.process_count)?),
        )?;
        sheet.field(
            "flow_count",
            Field::Count(i64::try_from(snapshot.flow_count)?),
        )?;
        sheet.field(
            "impact_count",
            Field::Count(i64::try_from(snapshot.impact_count)?),
        )?;
        sheet.field("a_nnz", a_nnz.map_or(Field::Unknown, Field::Count))?;
        sheet.field(
            "b_nnz",
            scale.map_or(Field::Unknown, |s| Field::Count(s.b_nnz)),
        )?;
        sheet.field(
            "c_nnz",
            scale.map_or(Field::Unknown, |s| Field::Count(s.c_nnz)),
        )?;
        sheet.field(
            "m_sparsity_estimated",
            scale.map_or(Field::Unknown, |s| Field::Percent(s.m_sparsity_estimated)),
        )?;

        self.directory(&mut sheet, scores, &limit)?;
        sheet.finish()
    }

    fn directory(&self, sheet: &mut Sheet<'_>, scores: &str, limit: &str) -> Result<()> {
        sheet.bar(3, 28, Style::Section, "02   /   工作表目录")?;
        sheet.header(&["工作表", "收录状态", "内容"])?;
        sheet.merge(2, 3);
        let grid = if self.processes.len() > self.limits.matrix_processes {
            format!("N > {limit} 已跳过")
        } else if self.edge_count.is_none() {
            "缺少技术圈分片".to_owned()
        } else {
            "完整二维方阵".to_owned()
        };
        let provider = match self.edge_count {
            None => "未提供链接",
            Some(count) if count > self.limits.detail_rows => "汇总+样本",
            Some(_) => "完整包含",
        };
        let sections = [
            ("完整包含", "计算身份、范围与矩阵规模"),
            ("完整包含", "过程索引、版本与定量参考"),
            (
                if self.coverage.is_some() {
                    "完整包含"
                } else {
                    "未提供诊断"
                },
                "奇异风险、匹配缺口、参考与分配",
            ),
            (provider, "消费过程、流与供应过程的版本及链接权重"),
            (grid.as_str(), "按供应方和消费方汇总活动需求"),
            (grid.as_str(), "单位矩阵减去技术矩阵，浅蓝色标出对角线"),
            ("稠密受限说明", "解矩阵规模估计与分析途径"),
            (scores, "每个过程的单位需求结果，按影响方法分列"),
        ];
        for (name, (status, note)) in TABS.iter().zip(sections) {
            sheet.row(26)?;
            sheet.text(0, Style::Normal, name)?;
            let badge = match status {
                "完整包含" | "完整二维方阵" => Style::Green,
                "汇总+样本" | "部分结果" => Style::Amber,
                _ => Style::Gray,
            };
            sheet.text(1, badge, status)?;
            sheet.merge(2, 3);
            sheet.text(2, Style::Normal, note)?;
        }
        Ok(())
    }

    fn cards(&self, sheet: &mut Sheet<'_>, a_nnz: Option<i64>) -> Result<()> {
        sheet.row(27)?;
        sheet.texts(
            0,
            Style::CardLabel,
            &[
                "矩阵过程数",
                "技术圈写入率",
                "矩阵规模与稀疏度",
                "奇异风险与就绪度",
            ],
        )?;
        sheet.row(36)?;
        sheet.numeric(0, Style::CardValue, self.processes.len())?;
        if let Some(c) = &self.coverage {
            sheet.number(1, Style::CardRate, c.matching.a_write_pct / 100.0)?;
            sheet.numeric(2, Style::CardValue, c.matrix_scale.a_nnz)?;
            sheet.text(3, Style::CardValue, &c.singular_risk.risk_level)?;
            sheet.row(36)?;
            sheet.texts(
                0,
                Style::CardSub,
                &[
                    "process_count",
                    "a_write_pct",
                    &format!(
                        "a_nnz  /  b_nnz {}  /  c_nnz {}\nM 稀疏度 {:.2}%",
                        c.matrix_scale.b_nnz,
                        c.matrix_scale.c_nnz,
                        c.matrix_scale.m_sparsity_estimated * 100.0
                    ),
                    &format!(
                        "risk_level  /  m_min_diag {}\nmissing_ref {}",
                        c.singular_risk
                            .m_min_diagonal
                            .map_or_else(|| "未提供".into(), |v| v.to_string()),
                        c.reference.missing_reference_count
                    ),
                ],
            )?;
        } else {
            sheet.text(1, Style::Gray, "未提供")?;
            if let Some(nnz) = a_nnz {
                sheet.numeric(2, Style::CardValue, nnz)?;
            } else {
                sheet.text(2, Style::Gray, "未提供")?;
            }
            sheet.text(3, Style::Gray, "未提供")?;
            sheet.row(26)?;
            sheet.texts(
                0,
                Style::CardSub,
                &["process_count", "a_write_pct", "a_nnz", "risk_level"],
            )?;
        }
        Ok(())
    }

    fn diagnostics(&self, zip: &mut Archive) -> Result<()> {
        use Field::{Count, Decimal, Percent, Text, Unknown};
        let mut sheet = Sheet::new(
            zip,
            self.cancellation,
            3,
            "B06000",
            &[44, 38, 23, 25, 18],
            (0, 1),
        )?;
        sheet.bar(4, 36, Style::Title, "风险与缺口告警   /   快照诊断")?;
        let Some(c) = &self.coverage else {
            sheet.bar(
                4,
                30,
                Style::Gray,
                "此 Bundle 未提供快照诊断，无法判断奇异风险与匹配缺口。",
            )?;
            return sheet.finish();
        };
        let r = &c.singular_risk;
        sheet.bar(
            4,
            28,
            Style::Section,
            "01   /   奇异风险   ·   SnapshotSingularRisk",
        )?;
        for (key, field) in [
            ("risk_level", Text(&r.risk_level)),
            ("m_zero_diagonal_count", Count(r.m_zero_diagonal_count)),
            (
                "m_non_positive_diagonal_count",
                r.m_non_positive_diagonal_count.map_or(Unknown, Count),
            ),
            (
                "m_negative_diagonal_count",
                r.m_negative_diagonal_count.map_or(Unknown, Count),
            ),
            ("m_min_diagonal", r.m_min_diagonal.map_or(Unknown, Decimal)),
            ("m_min_abs_diagonal", Decimal(r.m_min_abs_diagonal)),
            (
                "prefilter_diag_abs_ge_cutoff",
                Count(r.prefilter_diag_abs_ge_cutoff),
            ),
            (
                "postfilter_a_diag_abs_ge_cutoff",
                Count(r.postfilter_a_diag_abs_ge_cutoff),
            ),
        ] {
            sheet.field(key, field)?;
        }
        let m = &c.matching;
        sheet.bar(
            4,
            28,
            Style::Section,
            "02   /   匹配、参考与分配   ·   Matching / Reference / Allocation",
        )?;
        for (key, field) in [
            ("input_edges_total", Count(m.input_edges_total)),
            ("matched_unique_provider", Count(m.matched_unique_provider)),
            ("matched_multi_provider", Count(m.matched_multi_provider)),
            ("matched_multi_resolved", Count(m.matched_multi_resolved)),
            (
                "matched_multi_unresolved",
                Count(m.matched_multi_unresolved),
            ),
            (
                "matched_multi_fallback_equal",
                Count(m.matched_multi_fallback_equal),
            ),
            ("unmatched_no_provider", Count(m.unmatched_no_provider)),
            ("a_write_pct", Percent(m.a_write_pct / 100.0)),
            (
                "missing_reference_count",
                Count(c.reference.missing_reference_count),
            ),
            (
                "invalid_reference_count",
                Count(c.reference.invalid_reference_count),
            ),
            (
                "allocation_fraction_missing_count",
                Count(c.allocation.allocation_fraction_missing_count),
            ),
            (
                "allocation_fraction_invalid_count",
                Count(c.allocation.allocation_fraction_invalid_count),
            ),
        ] {
            sheet.field(key, field)?;
        }
        Self::gaps(&mut sheet, m)?;
        sheet.finish()
    }

    fn gaps(
        sheet: &mut Sheet<'_>,
        matching: &crate::snapshot_artifacts::SnapshotMatchingCoverage,
    ) -> Result<()> {
        sheet.bar(4, 28, Style::Section, "03   /   主要匹配缺口")?;
        let gaps = &matching.gap_summary;
        if gaps.unmatched_top_flows.is_empty() && gaps.process_gap_top.is_empty() {
            return if matching.unmatched_no_provider == 0 {
                sheet.bar(4, 26, Style::Green, "无未匹配流缺口")
            } else {
                sheet.bar(
                    4,
                    26,
                    Style::Amber,
                    &format!(
                        "有 {} 条链接未匹配到供应方，未提供主要缺口明细。",
                        matching.unmatched_no_provider
                    ),
                )
            };
        }
        if !gaps.unmatched_top_flows.is_empty() {
            sheet.header(&["unmatched_top_flows · flow_id", "flow_name", "count"])?;
            for flow in &gaps.unmatched_top_flows {
                sheet.row(22)?;
                sheet.text(0, Style::Normal, &flow.flow_id.to_string())?;
                sheet.text(
                    1,
                    Style::Normal,
                    flow.flow_name.as_deref().unwrap_or_default(),
                )?;
                sheet.numeric(2, Style::Count, flow.count)?;
            }
        }
        if !gaps.process_gap_top.is_empty() {
            sheet.header(&[
                "process_gap_top · process_id",
                "process_name",
                "input_edges_total",
                "unmatched_no_provider",
                "a_write_pct",
            ])?;
            for process in &gaps.process_gap_top {
                sheet.row(22)?;
                sheet.text(0, Style::Normal, &process.process_id.to_string())?;
                sheet.text(
                    1,
                    Style::Normal,
                    process.process_name.as_deref().unwrap_or_default(),
                )?;
                sheet.numeric(2, Style::Count, process.input_edges_total)?;
                sheet.numeric(3, Style::Count, process.unmatched_no_provider)?;
                sheet.number(4, Style::Percent, process.a_write_pct / 100.0)?;
            }
        }
        Ok(())
    }

    fn solution_note(&self, zip: &mut Archive, a_nnz: Option<i64>) -> Result<()> {
        let mut sheet = Sheet::new(
            zip,
            self.cancellation,
            7,
            "5F6368",
            &[36, 24, 24, 24],
            (0, 0),
        )?;
        sheet.bar(3, 38, Style::Title, "解矩阵 X   /   稠密受限说明")?;
        let n = self.processes.len();
        sheet.matrix_counts(n, a_nnz)?;
        let n = i64::try_from(n)?;
        sheet.field("估计稠密单元格数 (N × N)", Field::Count(n * n))?;
        sheet.bar(3, 30, Style::Section, "为什么不展开 X")?;
        sheet.bar(3, 58, Style::Note, "求解时会出现填充（Fill-in）。即使 A 很稀疏，间接需求也可能使 X 接近稠密。\n文件体积和打开时的内存占用会随 N² 增长。Excel 每张表最多容纳 16,384 列。")?;
        sheet.bar(3, 30, Style::Section, "查看计算结果与路径")?;
        sheet.bar(3, 54, Style::Note, "查看影响结果请转到 08_LCIA结果H。需要清单明细时请导出 Parquet 或 CSV 格式的 LCI。追踪上游来源时，请使用单过程贡献路径分析。")?;
        sheet.finish()
    }
}

fn visit_scores(
    files: &[&Artifact],
    process_count: usize,
    cancellation: &CancellationToken,
    mut accept: impl FnMut(LciaRecord) -> Result<()>,
) -> Result<()> {
    let mut previous_last = None;
    for file in files {
        let meta = &file.metadata;
        // Validate in manifest order. Sorting would hide reversed ranges.
        let range = match (meta.first_process_index, meta.last_process_index) {
            (None, None) => None,
            (Some(first), Some(last)) => {
                ensure!(
                    first <= last && last < process_count,
                    "invalid LCIA shard range"
                );
                ensure!(
                    previous_last.is_none_or(|prev| first > prev),
                    "overlapping or out-of-order LCIA shard ranges"
                );
                previous_last = Some(last);
                Some(first..=last)
            }
            _ => anyhow::bail!("incomplete LCIA shard range"),
        };
        visit(&[file], cancellation, |record: LciaRecord| {
            ensure!(
                range
                    .as_ref()
                    .is_none_or(|r| r.contains(&record.process_index)),
                "LCIA process index outside shard range"
            );
            accept(record)
        })?;
    }
    Ok(())
}

/// Legacy bundles may contain scores but no display metadata. Preserve the
/// first-seen method order and exact revisions without consulting a live catalog.
fn methods(
    artifacts: &[Artifact],
    scores: &[&Artifact],
    snapshot: &super::CalculationBundleSnapshot,
    cancellation: &CancellationToken,
) -> Result<Vec<ReleaseImpact>> {
    let files = artifacts_of_kind(artifacts, "method_axis");
    let mut impacts = Vec::new();
    if files.is_empty() {
        let mut seen = std::collections::HashSet::new();
        visit_scores(scores, snapshot.process_count, cancellation, |record| {
            let method = record.method;
            if seen.insert((method.id, method.version.clone())) {
                ensure!(
                    impacts.len() < MAX_COLUMNS - 6,
                    "method axis exceeds Excel column limit"
                );
                impacts.push(ReleaseImpact {
                    index: impacts.len(),
                    id: method.id,
                    version: method.version,
                    key: String::new(),
                    name: format!("方法 {}", impacts.len() + 1),
                    unit: String::new(),
                });
            }
            Ok(())
        })?;
    } else {
        visit(&files, cancellation, |impact: ReleaseImpact| {
            ensure!(
                impacts.len() < MAX_COLUMNS - 6,
                "method axis exceeds Excel column limit"
            );
            impacts.push(impact);
            Ok(())
        })?;
        ensure!(
            impacts.len() == snapshot.impact_count,
            "method_axis count does not match manifest impact_count"
        );
        impacts.sort_unstable_by_key(|impact| impact.index);
        ensure!(
            impacts
                .iter()
                .enumerate()
                .all(|(i, impact)| impact.index == i),
            "invalid method_axis indices"
        );
    }
    Ok(impacts)
}

impl Report<'_> {
    fn results(
        &self,
        zip: &mut Archive,
        artifacts: &[Artifact],
        snapshot: &super::CalculationBundleSnapshot,
    ) -> Result<&'static str> {
        let files = artifacts_of_kind(artifacts, "lcia");
        let impacts = methods(artifacts, &files, snapshot, self.cancellation)?;
        let lookup = impact_lookup(&impacts);
        ensure!(
            lookup.len() == impacts.len(),
            "duplicate method_axis revision"
        );
        let mut widths = vec![10, 40, 16, 46, 15, 16];
        widths.resize(6 + impacts.len(), 50);
        let mut sheet = Sheet::new(zip, self.cancellation, 8, "137333", &widths, (2, 3))?;
        sheet.bar(
            widths.len() - 1,
            38,
            Style::Title,
            "LCIA 结果 H   /   单位需求得分，空白表示未提供",
        )?;
        sheet.row(46)?;
        sheet.texts(
            0,
            Style::Header,
            &[
                "索引",
                "process_id (UUID)",
                "version",
                "process_name",
                "location",
                "unit",
            ],
        )?;
        for impact in &impacts {
            let title = if impact.unit.is_empty() {
                impact.name.clone()
            } else {
                format!("{} ({})", impact.name, impact.unit)
            };
            sheet.text(6 + impact.index, Style::Header, &title)?;
        }
        sheet.row(36)?;
        sheet.merge(0, 5);
        sheet.text(0, Style::Section, "方法标识与版本   /   UUID@version")?;
        for impact in &impacts {
            sheet.text(
                6 + impact.index,
                Style::Code,
                &format!("{}@{}", impact.id, impact.version),
            )?;
        }

        // Bundle v2 emits process-major LCIA records. Flush even empty process
        // rows, retaining just one row across shard boundaries.
        let mut current = 0;
        let mut values = vec![None; impacts.len()];
        let mut present = 0;
        visit_scores(&files, self.processes.len(), self.cancellation, |record| {
            ensure!(
                (current..self.processes.len()).contains(&record.process_index),
                "LCIA process index outside axis or out of order"
            );
            while current < record.process_index {
                present += self.result_row(&mut sheet, current, &mut values)?;
                current += 1;
            }
            let key = (record.method.id, record.method.version);
            let impact = lookup
                .get(&key)
                .ok_or_else(|| anyhow::anyhow!("LCIA method outside frozen axis"))?;
            ensure_finite(record.mean_amount, "LCIA score")?;
            ensure!(
                values[impact.index].replace(record.mean_amount).is_none(),
                "duplicate LCIA score for process and method"
            );
            Ok(())
        })?;
        while current < self.processes.len() {
            present += self.result_row(&mut sheet, current, &mut values)?;
            current += 1;
        }
        sheet.finish()?;
        Ok(if present == 0 {
            "未提供结果"
        } else if impacts.len() == snapshot.impact_count
            && present == self.processes.len() * snapshot.impact_count
        {
            "完整包含"
        } else {
            "部分结果"
        })
    }

    fn result_row(
        &self,
        sheet: &mut Sheet<'_>,
        i: usize,
        values: &mut [Option<f64>],
    ) -> Result<usize> {
        let p = &self.processes[i];
        let (style, number) = stripe(i);
        sheet.row(21)?;
        sheet.numeric(0, Style::CardSub, i)?;
        sheet.texts(
            1,
            style,
            &[
                &p.root_process.id.to_string(),
                &p.root_process.version,
                &self.labels[i].name,
                &self.labels[i].location,
                &p.quantitative_reference.reference_unit,
            ],
        )?;
        let mut present = 0;
        for (j, value) in values.iter_mut().enumerate() {
            if let Some(score) = value.take() {
                sheet.number(6 + j, number, score)?;
                present += 1;
            }
        }
        Ok(present)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calculation_bundle::{
        BuiltCalculationBundle, CalculationBundleWriter, DeterministicGzipNdjsonWriter,
        exports::load_processes, tests::fixture_writer,
    };
    use serde_json::json;
    use std::io::Read;
    use zip::ZipArchive;

    fn shard(writer: &mut CalculationBundleWriter, kind: &str, path: &str, records: &[Value]) {
        let mut file =
            DeterministicGzipNdjsonWriter::create(&writer.directory.path().join(path)).unwrap();
        for record in records {
            file.write(record).unwrap();
        }
        let (first, last) = if kind == "lcia" {
            let process =
                |row: &Value| usize::try_from(row["processIndex"].as_u64().unwrap()).unwrap();
            (process(&records[0]), process(records.last().unwrap()))
        } else {
            (0, 2)
        };
        writer.push_finished_ndjson(
            kind,
            "test.v1",
            path.to_owned(),
            first,
            last,
            file.finish().unwrap(),
        );
    }

    fn edit_shard(artifact: &mut Artifact, edit: impl FnOnce(&mut Vec<Value>)) {
        let mut rows = Vec::new();
        visit_gzip_ndjson(&artifact.local_path, |row| {
            rows.push(row);
            Ok(())
        })
        .unwrap();
        edit(&mut rows);
        let mut file = DeterministicGzipNdjsonWriter::create(&artifact.local_path).unwrap();
        for row in &rows {
            file.write(row).unwrap();
        }
        artifact.metadata.record_count = file.finish().unwrap().record_count;
    }

    const CONSUMER: &str = "11111111-1111-4111-8111-111111111111";
    const PROVIDER: &str = "22222222-2222-4222-8222-222222222222";
    const FLOW: &str = "33333333-3333-4333-8333-333333333333";

    fn edge(i: usize, j: usize, id: &str, weight: f64, amount: f64) -> Value {
        json!({
            "dependentProcessIndex":j, "balancingProcessIndex":i,
            "residualExchangeInternalId":id, "balancingReferenceExchangeInternalId":"ref-01",
            "flow":{"id":FLOW,"version":"03.00.001"}, "location":"CN-GD",
            "routingWeight":weight, "residualCoefficient":-amount/weight,
            "referenceCoefficient":1.0, "activityRequirement":amount
        })
    }

    fn source(id: &str, version: &str, name: &Value, location: &str) -> Value {
        json!({
            "datasetType":"process", "uuid":id,"version":version,
            "document":{"processDataSet":{"processInformation":{
                "dataSetInformation":{"name":name},
                "geography":{"locationOfOperationSupplyOrProduction":{"@location":location}}
            }}}
        })
    }

    fn write_graph(writer: &mut CalculationBundleWriter) {
        shard(
            writer,
            "source_closure",
            "source/source-closure.ndjson.gz",
            &[
                source(
                    CONSUMER,
                    "01.00.000",
                    &json!({
                        "baseName":[
                            {"@xml:lang":"en","#text":"Consumer"},
                            {"@xml:lang":"zh","#text":"消费过程"}
                        ],
                        "treatmentStandardsRoutes":"路线",
                        "mixAndLocationTypes":{"#text":"组合"}
                    }),
                    "CN",
                ),
                source(
                    PROVIDER,
                    "02.00.001",
                    &json!({"baseName":[
                        {"@xml:lang":"fr","#text":"Fournisseur"},{"@xml:lang":"en","#text":"Power & <'mix'>\"\u{0001}"}
                    ]}),
                    "US",
                ),
                source(
                    PROVIDER,
                    "02.00.002",
                    &json!({"baseName":[{"#text":"另一版本"}]}),
                    "DE",
                ),
                json!({"datasetType":"flow","uuid":PROVIDER,"version":"02.00.002","document":{}}),
            ],
        );
        shard(
            writer,
            "technosphere_edges",
            "graph/technosphere-000000.ndjson.gz",
            &[
                edge(1, 0, "ordinary", 1.0, 0.5),
                edge(1, 1, "loop", 1.0, 0.25),
                edge(0, 2, "positive", 1.0, 3.0),
                edge(1, 2, "negative", 1.0, -2.0),
            ],
        );
        shard(
            writer,
            "technosphere_edges",
            "graph/technosphere-000001.ndjson.gz",
            &[
                edge(1, 0, "split-a", 0.25, 0.25),
                edge(2, 0, "split-b", 0.75, 0.75),
                edge(0, 2, "cancel", 1.0, -3.0),
            ],
        );
    }

    fn fixture() -> BuiltCalculationBundle {
        let mut writer = fixture_writer();
        writer.artifacts.clear();
        let mut supplier = writer.processes[0].clone();
        supplier.root_process.id = PROVIDER.parse().unwrap();
        supplier.root_process.version = "02.00.001".into();
        supplier.process_index = 1;
        writer.processes.push(supplier.clone());
        supplier.process_index = 2;
        supplier.root_process.version = "02.00.002".into();
        writer.processes.push(supplier);
        let axis = json!(writer.processes);
        shard(
            &mut writer,
            "process_axis",
            "axes/processes.ndjson.gz",
            axis.as_array().unwrap(),
        );
        writer.impacts.truncate(2);
        writer.impacts[0].name = "气候变化".into();
        writer.impacts[0].unit = "kg CO2e".into();
        let methods = json!(writer.impacts);
        shard(
            &mut writer,
            "method_axis",
            "axes/methods.ndjson.gz",
            methods.as_array().unwrap(),
        );
        write_graph(&mut writer);
        let score = |i: usize, j: usize, v: f64| {
            json!({
                "processIndex":i, "method":{"id":methods[j]["id"],"version":methods[j]["version"]}, "meanAmount":v,
            })
        };
        shard(
            &mut writer,
            "lcia",
            "results/lcia-000000.ndjson.gz",
            &[score(0, 0, 0.0), score(0, 1, 12.25), score(1, 0, 0.125)],
        );
        shard(
            &mut writer,
            "lcia",
            "results/lcia-000001.ndjson.gz",
            &[score(2, 0, -0.5), score(2, 1, 3.0)],
        );
        writer.completed_result_chunks.insert(0);
        let c = &mut writer.coverage;
        c.matrix_scale.process_count = 3;
        c.matrix_scale.impact_count = 2;
        c.matrix_scale.a_nnz = 4;
        c.matrix_scale.c_nnz = 2;
        c.matrix_scale.m_nnz_estimated = 6;
        c.matrix_scale.m_sparsity_estimated = 1.0 / 3.0;
        c.matching.input_edges_total = 8;
        c.matching.unmatched_no_provider = 1;
        c.matching.matched_unique_provider = 6;
        c.matching.matched_multi_provider = 1;
        c.matching.matched_multi_resolved = 1;
        c.singular_risk.m_min_abs_diagonal = 0.75;
        c.matching.a_write_pct = 87.5;
        c.singular_risk.risk_level = "medium".into();
        c.singular_risk.m_min_diagonal = Some(0.75);
        c.matching.gap_summary = serde_json::from_value(json!({
            "unmatched_top_flows":[{"flow_id":FLOW,"flow_name":"未匹配流","count":1}],
            "process_gap_top":[{"process_id":CONSUMER,"process_name":"缺口过程","input_edges_total":8,
                "unmatched_no_provider":1,"a_write_pct":87.5}]
        })).unwrap();
        writer.finish().unwrap()
    }

    fn render(bundle: &BuiltCalculationBundle, limit: usize, cap: usize) -> [String; 8] {
        try_render(
            bundle,
            Limits {
                matrix_processes: limit,
                detail_rows: cap,
                ..REPORT_LIMITS
            },
        )
        .unwrap()
    }

    fn try_render(bundle: &BuiltCalculationBundle, limits: Limits) -> Result<[String; 8]> {
        let token = CancellationToken::default();
        let processes = load_processes(&bundle.artifacts, 3, &token).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("matrix-report.xlsx");
        write_matrix_report_xlsx_with_limits(
            &path,
            &bundle.manifest,
            &bundle.artifacts,
            &processes,
            &token,
            limits,
        )?;
        let mut archive = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        assert_eq!(archive.len(), 13);
        let mut part = |name: &str| {
            let mut entry = archive.by_name(name).unwrap();
            assert_eq!(entry.compression(), CompressionMethod::Deflated);
            assert_eq!(entry.version_needed(), 45, "ZIP64 member {name}");
            let mut xml = String::new();
            entry.read_to_string(&mut xml).unwrap();
            assert!(!xml.contains("<f>") && !xml.contains("<f ") && !xml.contains("<f/"));
            for retired in [
                ["lcia", "factor", "coverage"].join("_"),
                ["incomplete", "coverage"].join("_"),
            ] {
                assert!(!xml.contains(&retired));
            }
            xml
        };
        assert_eq!(
            part("[Content_Types].xml").matches("worksheet+xml").count(),
            8
        );
        assert!(part("_rels/.rels").contains("xl/workbook.xml"));
        let rels = part("xl/_rels/workbook.xml.rels");
        assert_eq!(rels.matches("Target=\"worksheets/").count(), 8);
        assert!(rels.contains("Target=\"styles.xml\""));
        let workbook = part("xl/workbook.xml");
        let names: Vec<_> = workbook
            .split("<sheet name=\"")
            .skip(1)
            .map(|s| s.split_once('"').unwrap().0)
            .collect();
        assert_eq!(
            names,
            [
                "01_计算总览",
                "02_参与计算过程",
                "03_风险与缺口告警",
                "04_Provider链接依据",
                "05_二维技术矩阵A",
                "06_二维Leontief_I-A",
                "07_解矩阵X说明",
                "08_LCIA结果H"
            ]
        );
        let styles = part("xl/styles.xml");
        for marker in [
            "1B365D",
            "2B4C7E",
            "E8F0FE",
            "EDF4FF",
            "E6F4EA",
            "FEF7E0",
            "F1F3F4",
            "F9FBFD",
            "#,##0",
            "0.0000",
            "0.000E+00",
            "0.00%",
        ] {
            assert!(styles.contains(marker));
        }
        let xfs = styles
            .split_once("<cellXfs ")
            .unwrap()
            .1
            .split_once("</cellXfs>")
            .unwrap()
            .0;
        let diagonal = xfs.split("<xf ").nth(Style::MatDiag as usize + 1).unwrap();
        assert!(diagonal.contains("fontId=\"4\" fillId=\"6\""));
        Ok(std::array::from_fn(|index| {
            let xml = part(&format!("xl/worksheets/sheet{}.xml", index + 1));
            assert!(xml.contains("<sheetPr><tabColor") && xml.contains("<cols>"));
            assert!(xml.contains("<mergeCells") && xml.ends_with("</worksheet>"));
            if [1, 3, 7].contains(&index) {
                assert!(xml.contains("state=\"frozen\""));
            }
            xml
        }))
    }

    fn cells(xml: &str) -> impl Iterator<Item = (&str, &str)> {
        xml.split("<c r=\"").skip(1).map(|s| {
            let (reference, rest) = s.split_once('"').unwrap();
            (reference, rest.split_once("</c>").unwrap().0)
        })
    }

    fn cell<'a>(xml: &'a str, address: &str) -> &'a str {
        cells(xml)
            .find(|(r, _)| *r == address)
            .unwrap_or_else(|| panic!("missing {address}"))
            .1
    }

    fn numbers(xml: &str) -> Vec<(&str, &str)> {
        cells(xml)
            .filter_map(|(r, body)| {
                let (_, value) = body.split_once("<v>")?;
                let value = value.strip_suffix("</v>").unwrap();
                assert!(value.parse::<f64>().unwrap().is_finite());
                Some((r, value))
            })
            .collect()
    }

    fn first_shard<'a>(bundle: &'a mut BuiltCalculationBundle, kind: &str) -> &'a mut Artifact {
        bundle
            .artifacts
            .iter_mut()
            .find(|a| a.metadata.kind == kind)
            .unwrap()
    }

    #[test]
    fn rejects_duplicate_scores_within_a_shard_and_across_legacy_shards() {
        for across_shards in [false, true] {
            let mut bundle = fixture();
            let mut shards = bundle
                .artifacts
                .iter_mut()
                .filter(|a| a.metadata.kind == "lcia");
            let first = shards.next().unwrap();
            if across_shards {
                let second = shards.next().unwrap();
                for file in [&mut *first, &mut *second] {
                    file.metadata.first_process_index = None;
                    file.metadata.last_process_index = None;
                }
                edit_shard(second, |rows| {
                    let mut duplicate = rows[0].clone();
                    duplicate["processIndex"] = json!(1);
                    rows.insert(0, duplicate);
                });
            } else {
                edit_shard(first, |rows| rows.insert(1, rows[0].clone()));
            }
            let error = try_render(&bundle, REPORT_LIMITS).unwrap_err();
            assert_eq!(
                error.to_string(),
                "duplicate LCIA score for process and method"
            );
        }
    }

    #[test]
    fn rejects_overlapping_reversed_and_inconsistent_lcia_ranges() {
        let mut bundle = fixture();
        let indices: Vec<_> = bundle
            .artifacts
            .iter()
            .enumerate()
            .filter_map(|(i, a)| (a.metadata.kind == "lcia").then_some(i))
            .collect();
        let [first, second] = [indices[0], indices[1]];
        bundle.artifacts[second].metadata.first_process_index = Some(1);
        let error = try_render(&bundle, REPORT_LIMITS).unwrap_err();
        assert!(error.to_string().contains("overlapping"));
        bundle.artifacts[second].metadata.first_process_index = Some(2);
        bundle.artifacts.swap(first, second);
        let error = try_render(&bundle, REPORT_LIMITS).unwrap_err();
        assert!(error.to_string().contains("out-of-order LCIA shard"));
        bundle.artifacts.swap(first, second);
        bundle.artifacts[first].metadata.last_process_index = Some(0);
        let error = try_render(&bundle, REPORT_LIMITS).unwrap_err();
        assert!(error.to_string().contains("outside shard range"));
    }

    #[test]
    fn method_count_controls_axis_validation_and_legacy_completeness() {
        let mut bundle = fixture();
        edit_shard(first_shard(&mut bundle, "method_axis"), |rows| {
            rows.truncate(1);
        });
        let error = try_render(&bundle, REPORT_LIMITS).unwrap_err();
        assert_eq!(
            error.to_string(),
            "method_axis count does not match manifest impact_count"
        );

        bundle
            .artifacts
            .retain(|a| a.metadata.kind != "method_axis");
        for file in bundle
            .artifacts
            .iter_mut()
            .filter(|a| a.metadata.kind == "lcia")
        {
            edit_shard(file, |rows| {
                let method = rows[0]["method"].clone();
                rows.retain(|r| r["method"] == method);
            });
        }
        // All processes have the one inferred method, but the manifest expects two.
        let summary = &render(&bundle, 3, 7)[0];
        assert!(summary.contains("部分结果"));
        bundle.manifest.snapshot.impact_count = 1;
        let summary = &render(&bundle, 3, 7)[0];
        assert!(!summary.contains("部分结果"));
        assert!(summary.split_once(TABS[7]).unwrap().1.contains("完整包含"));
    }

    #[test]
    fn legacy_missing_gap_details_do_not_hide_unmatched_edges() {
        let mut bundle = fixture();
        let path = first_shard(&mut bundle, "coverage").local_path.clone();
        let mut coverage: Value = serde_json::from_reader(File::open(&path).unwrap()).unwrap();
        let matching = &mut coverage["snapshotCoverage"]["matching"];
        matching.as_object_mut().unwrap().remove("gap_summary");
        matching["unmatched_no_provider"] = json!(17);
        std::fs::write(&path, serde_json::to_vec(&coverage).unwrap()).unwrap();
        let risks = &render(&bundle, 3, 7)[2];
        assert!(!risks.contains("无未匹配流缺口"));
        assert!(cells(risks).any(|(_, body)| {
            body.contains("17 条链接未匹配到供应方，未提供主要缺口明细")
                && body.contains(&format!("s=\"{}\"", Style::Amber as usize))
        }));
        coverage["snapshotCoverage"]["matching"]["unmatched_no_provider"] = json!(0);
        std::fs::write(&path, serde_json::to_vec(&coverage).unwrap()).unwrap();
        assert!(render(&bundle, 3, 7)[2].contains("无未匹配流缺口"));
    }

    #[test]
    fn source_closure_rejects_duplicate_and_mismatched_process_revisions() {
        for (id, version, duplicate, expected) in [
            (CONSUMER, "01.00.000", true, "duplicate source_closure"),
            (PROVIDER, "01.00.000", false, "UUID mismatch"),
            (CONSUMER, "01.00.001", false, "version mismatch"),
        ] {
            let mut bundle = fixture();
            edit_shard(first_shard(&mut bundle, "source_closure"), |rows| {
                let dataset = &mut rows[0]["document"]["processDataSet"];
                dataset["processInformation"]["dataSetInformation"]["common:UUID"] = json!(id);
                dataset["administrativeInformation"]["publicationAndOwnership"]["common:dataSetVersion"] =
                    json!(version);
                if duplicate {
                    rows.push(rows[0].clone());
                }
            });
            let error = try_render(&bundle, REPORT_LIMITS).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn cell_text_preserves_literal_xstrings_and_normalizes_carriage_returns() {
        let mut bundle = fixture();
        edit_shard(first_shard(&mut bundle, "source_closure"), |rows| {
            rows[0]["document"]["processDataSet"]["processInformation"]["dataSetInformation"]["name"] =
                json!({"baseName":"中文_x000D_&<\r\n_xaB3F_\r_x005F_ _xZZZZ_"});
        });
        let processes = &render(&bundle, 3, 7)[1];
        assert!(
            cell(processes, "E3")
                .contains("中文_x005F_x000D_&amp;&lt;\n_x005F_xaB3F_\n_x005F_x005F_ _xZZZZ_")
        );
        assert!(!processes.contains('\r'));
    }

    #[test]
    fn exact_sparse_matrices_revision_pairs_and_scores() {
        let bundle = fixture();
        let [summary, processes, risks, edges, a, m, x, h] = render(&bundle, 3, 7);
        assert!(summary.contains(&bundle.bundle_content_hash));
        assert!(summary.contains("split_by_process_volume"));
        assert!(cell(&summary, "B4").contains("<v>0.875</v>"));
        assert_eq!(summary.matches("完整二维方阵").count(), 2);
        assert!(cell(&processes, "E3").contains("消费过程 · 路线 · 组合"));
        assert!(cell(&processes, "E4").contains("Power &amp; &lt;&apos;mix&apos;&gt;&quot;"));
        assert!(!processes.contains('\u{0001}'));
        assert!(cell(&processes, "F4").contains("US"));
        assert!(cell(&processes, "F5").contains("DE"));
        assert!(cell(&processes, "E5").contains("另一版本"));
        for marker in ["medium", "m_min_diagonal", "未匹配流", "缺口过程", "0.875"] {
            assert!(risks.contains(marker));
        }
        for (address, value) in [
            ("B3", CONSUMER),
            ("C3", "01.00.000"),
            ("D3", "消费过程"),
            ("E3", FLOW),
            ("F3", "03.00.001"),
            ("G3", "ordinary"),
            ("H3", PROVIDER),
            ("I3", "02.00.001"),
            ("J3", "Power"),
            ("K3", "ref-01"),
            ("P3", "CN-GD"),
        ] {
            assert!(cell(&edges, address).contains(value), "{address}");
        }
        assert_eq!(
            numbers(&a),
            [("B4", "0.75"), ("C4", "0.25"), ("D4", "-2"), ("B5", "0.75")]
        );
        assert_eq!(
            numbers(&m),
            [
                ("B3", "1"),
                ("B4", "-0.75"),
                ("C4", "0.75"),
                ("D4", "2"),
                ("B5", "-0.75"),
                ("D5", "1")
            ]
        );
        for r in ["B3", "C4", "D5"] {
            assert!(cell(&m, r).contains(&format!("s=\"{}\"", Style::MatDiag as usize)));
        }
        assert!(cell(&x, "B4").contains("<v>9</v>"));
        assert!(cell(&h, "G2").contains("气候变化 (kg CO2e)"));
        let methods = crate::calculation_bundle::exports::load_impacts(&bundle.artifacts).unwrap();
        for (addr, method) in ["G3", "H3"].into_iter().zip(methods) {
            assert!(cell(&h, addr).contains(&format!("{}@{}", method.id, method.version)));
        }
        assert!(h.contains("ySplit=\"3\""));
        assert_eq!(
            numbers(&h),
            [
                ("A4", "0"),
                ("G4", "0"),
                ("H4", "12.25"),
                ("A5", "1"),
                ("G5", "0.125"),
                ("A6", "2"),
                ("G6", "-0.5"),
                ("H6", "3")
            ]
        );
        assert!(!cells(&h).any(|(r, _)| r == "H5"));
    }

    #[test]
    fn over_limit_skips_only_square_grids() {
        let [summary, processes, _, edges, a, m, _, h] = render(&fixture(), 2, 7);
        assert_eq!(summary.matches("N &gt; 2 已跳过").count(), 2);
        for grid in [a, m] {
            assert!(grid.contains("已跳过") && grid.contains("graph/technosphere-*.ndjson.gz"));
            assert!(!grid.contains("P0000"));
            assert_eq!(numbers(&grid), [("B3", "3"), ("B4", "4"), ("B5", "2")]);
        }
        assert!(processes.contains("P0002"));
        assert_eq!(edges.matches("<row ").count(), 9);
        assert!(cell(&h, "H6").contains("<v>3</v>"));
    }

    #[test]
    fn sample_prioritizes_splits_then_first_ordinary_without_changing_matrices() {
        let bundle = fixture();
        let [summary, _, _, edges, a, m, _, _] = render(&bundle, 3, 3);
        assert!(summary.contains("汇总+样本"));
        assert!(edges.contains("共 7 条，最多展示 3 条") && edges.contains("Audit"));
        assert!(cell(&edges, "A1").contains(&format!("s=\"{}\"", Style::Amber as usize)));
        assert_eq!(edges.matches("<row ").count(), 5);
        for (addr, id) in [("G3", "split-a"), ("G4", "split-b"), ("G5", "ordinary")] {
            assert!(cell(&edges, addr).contains(id));
        }
        let full = render(&bundle, 3, 7);
        assert_eq!(a, full[4]);
        assert_eq!(m, full[5]);
        let one = render(&bundle, 3, 1);
        assert!(one[3].contains("split-a") && !one[3].contains("split-b"));
    }

    #[test]
    fn near_unit_split_precedes_unit_weight_edges() {
        let mut bundle = fixture();
        edit_shard(first_shard(&mut bundle, "technosphere_edges"), |rows| {
            rows[1]["routingWeight"] = json!(0.999_999_999_999_5);
        });
        let edges = &render(&bundle, 3, 1)[3];
        assert!(cell(edges, "G3").contains("loop"));
        assert!(cell(edges, "L3").contains("<v>0.9999999999995</v>"));
    }

    #[test]
    fn provider_buffer_cap_keeps_late_splits_and_counts_distinct_coordinates_only() {
        let bundle = fixture();
        let full = render(&bundle, 3, 7);
        // Seven edges touch five coordinates, including a pair that sums to zero.
        let sampled = try_render(
            &bundle,
            Limits {
                detail_rows: 4,
                ordinary_bytes: 4 * size_of::<Edge>() + 1,
                matrix_nonzeros: 5,
                ..REPORT_LIMITS
            },
        )
        .unwrap();
        assert_eq!(sampled[3].matches("<row ").count(), 4);
        assert!(cell(&sampled[3], "G3").contains("split-a"));
        assert!(cell(&sampled[3], "G4").contains("split-b"));
        assert_eq!(sampled[4..=5], full[4..=5]);
        let error = try_render(
            &bundle,
            Limits {
                matrix_nonzeros: 4,
                ..REPORT_LIMITS
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("distinct coordinate limit"));
    }

    #[test]
    fn compressed_file_limit_stops_zip_writes_and_allows_header_rewrites() {
        let bundle = fixture();
        let token = CancellationToken::default();
        let processes = load_processes(&bundle.artifacts, 3, &token).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.xlsx");
        let write = |file_bytes| {
            write_matrix_report_xlsx_with_limits(
                &path,
                &bundle.manifest,
                &bundle.artifacts,
                &processes,
                &token,
                Limits {
                    file_bytes,
                    ..REPORT_LIMITS
                },
            )
        };
        write(MAX_FILE_BYTES).unwrap();
        let actual = path.metadata().unwrap().len();
        write(actual).unwrap();
        assert_eq!(
            ZipArchive::new(File::open(&path).unwrap()).unwrap().len(),
            13
        );
        let error = write(1024).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("compressed matrix report exceeds 1024 byte limit"),
            "{error}"
        );
        assert!(path.metadata().unwrap().len() <= 1024);
    }

    #[test]
    fn rejects_nonfinite_cells_and_honors_cancellation_at_both_boundaries() {
        let bundle = fixture();
        let mut processes =
            load_processes(&bundle.artifacts, 3, &CancellationToken::default()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("matrix-report.xlsx");
        for stage in [
            "calculation_export_matrix_report_xlsx_start",
            "calculation_export_matrix_report_xlsx_finish",
        ] {
            let token = CancellationToken::default();
            token.cancel_at_stage(stage);
            let error = write_matrix_report_xlsx(
                &path,
                &bundle.manifest,
                &bundle.artifacts,
                &processes,
                &token,
            )
            .unwrap_err();
            assert!(
                matches!(error.downcast_ref::<crate::resource::ResourceError>(),
                Some(crate::resource::ResourceError::Cancelled { stage: actual }) if *actual == stage)
            );
        }
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            processes[1].quantitative_reference.mean_amount = value;
            let error = write_matrix_report_xlsx(
                &path,
                &bundle.manifest,
                &bundle.artifacts,
                &processes,
                &CancellationToken::default(),
            )
            .unwrap_err();
            assert!(error.to_string().contains("must be finite"));
        }
    }

    #[test]
    fn legacy_axes_keep_identities_and_do_not_invent_evidence() {
        let mut bundle = fixture();
        bundle
            .artifacts
            .retain(|a| !matches!(a.metadata.kind.as_str(), "coverage" | "source_closure"));
        let [summary, _, _, _, a, m, _, _] = render(&bundle, 3, 7);
        assert!(cell(&summary, "C4").contains("<v>4</v>"));
        assert!(cell(&a, "A3").contains(">P0000</t>"));
        assert!(cell(&m, "C4").contains("<v>0.75</v>"));
        bundle
            .artifacts
            .retain(|a| matches!(a.metadata.kind.as_str(), "process_axis" | "lcia"));
        let [summary, processes, risks, _, a, m, _, h] = render(&bundle, 3, 7);
        assert!(summary.contains("未提供诊断") && risks.contains("未提供快照诊断"));
        assert!(a.contains("无法还原") && m.contains("无法还原"));
        assert!(cell(&processes, "C5").contains(PROVIDER));
        assert!(cell(&processes, "D5").contains("02.00.002"));
        assert!(cell(&processes, "E5").contains("></t>"));
        assert!(cell(&h, "G3").contains('@'));
        assert!(cell(&h, "H4").contains("<v>12.25</v>"));
    }
}
