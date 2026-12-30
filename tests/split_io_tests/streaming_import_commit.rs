//! Streaming import commit tests.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use akort_design::engine::{
    CommitFailpoint, CommitHooks, DesignEngine, DesignEngineConfig, TX_ACTIVE_DIR, TX_STAGING_DIR,
    TxManager,
};
use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::FileSection;
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetSourceHandle, AssetStore, AssetStream, AssetStreamSource,
    EditPlan, FilePrecondition, NodeId, NodeKind, NodeRecord, PageMeta, PlannedFileWrite,
    PlannedStreamSource,
};
use akort_design::kiwi::convert::{FigImportSource, import_fig_source_with_budget_and_limits};
use akort_design::kiwi::{compile_fig, read_zip_archive};
use akort_design::lang::AkDesignFormatter;
use akort_design::limits::{DesignLimits, MAX_IMAGE_ENCODED_BYTES, RequestMemoryBudget};
use akort_design::split_io::serialize_fig_envelope_sidecar;
use akort_design::split_io::split_import::{
    BudgetedEditPlan, plan_single_file_import_with_budget, split_import_with_budget,
};
use akort_design::split_io::sync_back::sync_back_with_budget;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::common::{MockFormatter, build_rich_document, plan_to_split_project};

const MIB: u64 = 1024 * 1024;
const MEMORY_CEILING: usize = 64 * MIB as usize;
const BLOCK: usize = 64 * 1024;
const COMMIT_BUFFER: usize = 64 * 1024;
const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const JPEG_MAGIC: [u8; 8] = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46];

/// Deterministic bytes that start with `magic` and differ per seed and per block.
#[derive(Clone, Copy)]
struct Pattern {
    magic: [u8; 8],
    seed: u64,
    len: u64,
}

impl Pattern {
    fn png(seed: u64, len: u64) -> Self {
        Self {
            magic: PNG_MAGIC,
            seed,
            len,
        }
    }

    fn reader(self) -> PatternReader {
        PatternReader {
            pattern: self,
            pos: 0,
            block: (0..BLOCK).map(|i| (i % 251) as u8).collect(),
        }
    }

    fn sha256(self) -> String {
        sha256_of(self.reader())
    }
}

struct PatternReader {
    pattern: Pattern,
    pos: u64,
    block: Vec<u8>,
}

impl Read for PatternReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let index = self.pos / BLOCK as u64;
        let offset = (self.pos % BLOCK as u64) as usize;
        if offset == 0 {
            let head = if index == 0 {
                self.pattern.magic
            } else {
                [0; 8]
            };
            let stamp = (self.pattern.seed << 32) ^ index;
            self.block[..8].copy_from_slice(&head);
            self.block[8..16].copy_from_slice(&stamp.to_le_bytes());
        }
        let left = usize::try_from(self.pattern.len - self.pos).unwrap_or(usize::MAX);
        let take = buf.len().min(BLOCK - offset).min(left);
        buf[..take].copy_from_slice(&self.block[offset..offset + take]);
        self.pos += take as u64;
        Ok(take)
    }
}

/// Streams `body`, but may declare another length or fail once the body is consumed.
struct TestSource {
    body: Pattern,
    declared_len: u64,
    fails_at_end: bool,
    bytes_read: Arc<AtomicU64>,
}

impl TestSource {
    fn new(body: Pattern) -> Self {
        Self {
            body,
            declared_len: body.len,
            fails_at_end: false,
            bytes_read: Arc::new(AtomicU64::new(0)),
        }
    }
}

struct TestReader {
    body: PatternReader,
    fails_at_end: bool,
    bytes_read: Arc<AtomicU64>,
}

impl Read for TestReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read_n = self.body.read(buf)?;
        self.bytes_read.fetch_add(read_n as u64, Ordering::SeqCst);
        if read_n == 0 && self.fails_at_end && !buf.is_empty() {
            return Err(io::Error::other("injected read failure"));
        }
        Ok(read_n)
    }
}

impl AssetStreamSource for TestSource {
    fn byte_len(&self) -> u64 {
        self.declared_len
    }

    fn open(&self) -> DesignResult<AssetStream<'_>> {
        Ok(AssetStream {
            byte_len: self.declared_len,
            reader: Box::new(TestReader {
                body: self.body.reader(),
                fails_at_end: self.fails_at_end,
                bytes_read: Arc::clone(&self.bytes_read),
            }),
        })
    }
}

struct FileSource(FileSection);

impl AssetStreamSource for FileSource {
    fn byte_len(&self) -> u64 {
        self.0.len()
    }

    fn open(&self) -> DesignResult<AssetStream<'_>> {
        Ok(AssetStream {
            byte_len: self.0.len(),
            reader: Box::new(self.0.reader(0, self.0.len())?),
        })
    }
}

fn sha256_of(mut reader: impl Read) -> String {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0_u8; BLOCK];
    loop {
        let read_n = reader.read(&mut chunk).expect("read bytes to hash");
        if read_n == 0 {
            return hex::encode(hasher.finalize());
        }
        hasher.update(&chunk[..read_n]);
    }
}

fn file_sha256(path: &Path) -> String {
    sha256_of(File::open(path).unwrap_or_else(|err| panic!("open {}: {err}", path.display())))
}

fn assert_limit<T>(result: DesignResult<T>, expected: &str, expected_max: usize) {
    match result {
        Err(DesignError::LimitExceeded { limit, max, .. }) => {
            assert_eq!((limit, max), (expected, expected_max as u64));
        }
        Err(other) => panic!("expected LimitExceeded({expected}), got {other:?}"),
        Ok(_) => panic!("expected LimitExceeded({expected}), got success"),
    }
}

fn entry_count(dir: &Path) -> usize {
    match fs::read_dir(dir) {
        Ok(entries) => entries.count(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => 0,
        Err(err) => panic!("list {}: {err}", dir.display()),
    }
}

fn assert_no_pending_tx(root: &Path, tx: &TxManager) {
    assert_eq!(entry_count(&root.join(TX_STAGING_DIR)), 0, "staging");
    assert_eq!(entry_count(&root.join(TX_ACTIVE_DIR)), 0, "active");
    tx.check_read_only_clean().expect("no pending transaction");
}

fn streamed_write(rel_path: &str, sha256: &str, source: TestSource) -> PlannedFileWrite {
    PlannedFileWrite {
        rel_path: rel_path.to_owned(),
        contents: Vec::new(),
        precondition: FilePrecondition::Absent,
        stream_source: Some(PlannedStreamSource::new(
            sha256,
            AssetSourceHandle::new(source),
        )),
    }
}

fn plan_of(writes: Vec<PlannedFileWrite>) -> EditPlan {
    EditPlan {
        description: "streamed test commit".to_owned(),
        writes,
        deletes: Vec::new(),
    }
}

fn add_lazy(store: &mut AssetStore, source: impl AssetStreamSource + 'static, ext: &str) -> String {
    let sha = sha256_of(source.open().expect("open source").reader);
    let snapshot = AssetSnapshot {
        sha256: sha.clone(),
        ext: ext.to_owned(),
        width: None,
        height: None,
        byte_len: usize::try_from(source.byte_len()).expect("asset length"),
    };
    store.insert_lazy(sha.clone(), AssetSourceHandle::new(source), snapshot);
    sha
}

fn lazy_store(source: impl AssetStreamSource + 'static, ext: &str) -> AssetStore {
    let mut store = AssetStore::new();
    add_lazy(&mut store, source, ext);
    store
}

/// Compares every planned write with the file on disk, hashing by streaming.
fn assert_plan_on_disk(root: &Path, plan: &EditPlan) {
    for write in &plan.writes {
        let expected = match &write.stream_source {
            Some(stream) => stream.sha256.clone(),
            None => sha256_of(write.contents.as_slice()),
        };
        let path = root.join(&write.rel_path);
        assert_eq!(file_sha256(&path), expected, "{}", write.rel_path);
        let len = fs::metadata(&path).expect("metadata").len();
        assert_eq!(len, write.planned_len(), "{}", write.rel_path);
    }
}

/// Writes a valid non-interlaced RGBA PNG of xorshift noise, one row at a time.
fn write_noise_png(path: &Path, edge: u32) {
    let file = BufWriter::new(File::create(path).expect("create png"));
    let mut encoder = png::Encoder::new(file, edge, edge);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::NoCompression);
    let mut writer = encoder.write_header().expect("png header");
    let mut rows = writer.stream_writer().expect("png stream");
    let mut row = vec![0_u8; edge as usize * 4];
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    for _ in 0..edge {
        for word in row.as_chunks_mut::<8>().0 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            word.copy_from_slice(&state.to_le_bytes());
        }
        rows.write_all(&row).expect("png row");
    }
    rows.finish().expect("finish png rows");
    writer.finish().expect("finish png");
    let len = fs::metadata(path).expect("png metadata").len();
    assert!(len > MAX_IMAGE_ENCODED_BYTES as u64, "png is only {len}");
}

/// Minimal writer of a `.fig` ZIP with stored entries; bodies are streamed to disk.
struct FigWriter {
    file: File,
    central: Vec<u8>,
    entries: u16,
}

impl FigWriter {
    fn create(path: &Path) -> io::Result<Self> {
        Ok(Self {
            file: File::create(path)?,
            central: Vec::new(),
            entries: 0,
        })
    }

    /// The 26 bytes shared by local and central headers, from "version needed" to "extra length".
    fn shared_fields(crc: u32, len: u32, name_len: u16) -> Vec<u8> {
        let mut out = Vec::new();
        for value in [20_u16, 0, 0, 0, 0x0021] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        for value in [crc, len, len] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        for value in [name_len, 0] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out
    }

    fn add(&mut self, name: &str, mut body: impl Read) -> io::Result<()> {
        let name_len = u16::try_from(name.len()).expect("short entry name");
        let offset = self.file.stream_position()?;
        self.file.write_all(&0x0403_4b50_u32.to_le_bytes())?;
        self.file.write_all(&Self::shared_fields(0, 0, name_len))?;
        self.file.write_all(name.as_bytes())?;

        let mut crc = crc32fast::Hasher::new();
        let mut len = 0_u32;
        let mut chunk = vec![0_u8; BLOCK];
        loop {
            let read_n = body.read(&mut chunk)?;
            if read_n == 0 {
                break;
            }
            crc.update(&chunk[..read_n]);
            self.file.write_all(&chunk[..read_n])?;
            len += u32::try_from(read_n).expect("chunk length");
        }
        let fields = Self::shared_fields(crc.finalize(), len, name_len);
        self.file.seek(SeekFrom::Start(offset + 4))?;
        self.file.write_all(&fields)?;
        self.file.seek(SeekFrom::End(0))?;

        let offset = u32::try_from(offset).expect("fixture stays below 4 GiB");
        self.central
            .extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        self.central.extend_from_slice(&20_u16.to_le_bytes());
        self.central.extend_from_slice(&fields);
        self.central.extend_from_slice(&[0; 10]);
        self.central.extend_from_slice(&offset.to_le_bytes());
        self.central.extend_from_slice(name.as_bytes());
        self.entries += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        let offset = u32::try_from(self.file.stream_position()?).expect("central offset");
        let size = u32::try_from(self.central.len()).expect("central size");
        self.file.write_all(&self.central)?;
        let mut tail = 0x0605_4b50_u32.to_le_bytes().to_vec();
        for value in [0, 0, self.entries, self.entries] {
            tail.extend_from_slice(&value.to_le_bytes());
        }
        tail.extend_from_slice(&size.to_le_bytes());
        tail.extend_from_slice(&offset.to_le_bytes());
        tail.extend_from_slice(&0_u16.to_le_bytes());
        self.file.write_all(&tail)
    }
}

fn canvas_bytes() -> Vec<u8> {
    let page_id = NodeId::new("page-1");
    let rect_id = NodeId::new("rect-1");
    let rect = NodeRecord {
        id: rect_id.clone(),
        parent: Some(page_id.clone()),
        kind: NodeKind::Rectangle,
        name: "StreamedRect".to_owned(),
        width: 100.0,
        height: 100.0,
        ..Default::default()
    };
    let doc = AkDesignDocument {
        name: "Streamed".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id,
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![rect_id.clone()],
        }],
        nodes: BTreeMap::from([(rect_id, rect)]),
        ..Default::default()
    };
    let fig = compile_fig(&doc, &AssetStore::new(), None).expect("compile small fig");
    read_zip_archive(&fig)
        .expect("read small fig")
        .remove("canvas.fig")
        .expect("canvas.fig entry")
}

/// Writes a `.fig` with an optional PNG file plus patterned images; returns the image digests.
fn write_fig(path: &Path, png: Option<&Path>, patterns: &[Pattern]) -> Vec<String> {
    let mut fig = FigWriter::create(path).expect("create fig");
    fig.add("canvas.fig", canvas_bytes().as_slice())
        .expect("canvas entry");
    let mut digests = Vec::new();
    if let Some(png) = png {
        fig.add(
            &format!("images/{:040x}", 0),
            File::open(png).expect("open png"),
        )
        .expect("png entry");
        digests.push(file_sha256(png));
    }
    for (index, pattern) in patterns.iter().enumerate() {
        fig.add(&format!("images/{:040x}", index + 1), pattern.reader())
            .expect("pattern entry");
        digests.push(pattern.sha256());
    }
    fig.finish().expect("finish fig");
    digests
}

#[test]
fn sidecar_bytes_are_charged_until_the_guard_drops() {
    type Planner<'a> = Box<dyn Fn(&RequestMemoryBudget) -> DesignResult<BudgetedEditPlan> + 'a>;

    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();
    let limits = DesignLimits::default();
    let no_digests = BTreeMap::new();
    let roomy = RequestMemoryBudget::new(MEMORY_CEILING);
    let split = split_import_with_budget(&doc, &assets, &no_digests, &formatter, &limits, &roomy)
        .expect("split import");
    let (project, digests) = plan_to_split_project(&split.plan, assets.clone());

    let planners: [(&str, Planner<'_>); 3] = [
        (
            "home.akd.fig-envelope.json",
            Box::new(|budget| {
                plan_single_file_import_with_budget(
                    "home",
                    &doc,
                    &assets,
                    &no_digests,
                    &formatter,
                    &limits,
                    budget,
                )
            }),
        ),
        (
            "preservation/fig-envelope.json",
            Box::new(|budget| {
                split_import_with_budget(&doc, &assets, &no_digests, &formatter, &limits, budget)
            }),
        ),
        (
            "preservation/fig-envelope.json",
            Box::new(|budget| {
                sync_back_with_budget(&doc, &project, None, &digests, &formatter, &limits, budget)
            }),
        ),
    ];

    for (index, (sidecar_path, plan)) in planners.iter().enumerate() {
        let budget = RequestMemoryBudget::new(MEMORY_CEILING);
        let held = budget.try_reserve(1_000).expect("earlier reservation");
        let budgeted = plan(&budget).expect("plan");
        let sidecar = budgeted
            .plan
            .writes
            .iter()
            .find(|write| write.rel_path == *sidecar_path)
            .expect("sidecar write");
        assert!(!sidecar.contents.is_empty());
        let resident: usize = budgeted.plan.writes.iter().map(|w| w.contents.len()).sum();
        assert!(
            budgeted.guard.reserved_bytes() >= resident,
            "planner {index}: guard {} covers less than {resident} planned bytes",
            budgeted.guard.reserved_bytes()
        );
        assert_eq!(
            budget.current_bytes(),
            held.bytes() + budgeted.guard.reserved_bytes(),
            "planner {index}"
        );
        drop(budgeted);
        assert_eq!(budget.current_bytes(), held.bytes(), "planner {index}");

        let measured = RequestMemoryBudget::new(MEMORY_CEILING);
        plan(&measured).expect("measure peak");
        let peak = measured.peak_bytes();
        plan(&RequestMemoryBudget::new(peak)).expect("a budget equal to the peak is enough");
        let tight = RequestMemoryBudget::new(peak - 1);
        assert_limit(plan(&tight), "MAX_PEAK_REQUEST_BYTES", peak - 1);
        assert_eq!(tight.current_bytes(), 0, "planner {index}");
    }

    let preserved = doc.preserved.as_deref().expect("preserved data");
    let budget = RequestMemoryBudget::new(MEMORY_CEILING);
    let (bytes, reservation) =
        serialize_fig_envelope_sidecar(preserved, &doc, &budget).expect("sidecar");
    assert!(reservation.bytes() >= bytes.len());
    assert_eq!(budget.current_bytes(), reservation.bytes());
    drop(reservation);
    assert_eq!(budget.current_bytes(), 0);
    let tight = RequestMemoryBudget::new(bytes.len() - 1);
    assert_limit(
        serialize_fig_envelope_sidecar(preserved, &doc, &tight),
        "MAX_PEAK_REQUEST_BYTES",
        bytes.len() - 1,
    );
}

#[test]
fn streamed_write_larger_than_the_budget_commits_through_a_charged_buffer() {
    let body = Pattern::png(1, 3 * MIB + 17);
    let sha = body.sha256();
    let rel_path = format!("assets/{sha}.png");
    let limits = DesignLimits::default();

    let dir = TempDir::new().expect("tempdir");
    let tx = TxManager::new(dir.path()).expect("tx manager");
    let plan = plan_of(vec![streamed_write(&rel_path, &sha, TestSource::new(body))]);
    let budget = RequestMemoryBudget::new(MIB as usize);
    let held = budget.try_reserve(1_000).expect("earlier reservation");
    let peak_before = budget.peak_bytes();
    let report = tx
        .commit_edit_plan_with_budget(&plan, &limits, None, &budget)
        .expect("commit");
    assert_eq!(report.applied_writes, 1);
    assert!(budget.peak_bytes() >= peak_before + COMMIT_BUFFER);
    assert!(budget.peak_bytes() <= budget.limit_bytes());
    assert_eq!(budget.current_bytes(), held.bytes());
    assert_plan_on_disk(dir.path(), &plan);
    assert_no_pending_tx(dir.path(), &tx);

    let dir = TempDir::new().expect("tempdir");
    let tx = TxManager::new(dir.path()).expect("tx manager");
    let source = TestSource::new(body);
    let bytes_read = Arc::clone(&source.bytes_read);
    let plan = plan_of(vec![streamed_write(&rel_path, &sha, source)]);
    let tiny = RequestMemoryBudget::new(COMMIT_BUFFER - 1);
    assert_limit(
        tx.commit_edit_plan_with_budget(&plan, &limits, None, &tiny),
        "MAX_PEAK_REQUEST_BYTES",
        COMMIT_BUFFER - 1,
    );
    assert_eq!(bytes_read.load(Ordering::SeqCst), 0);
    assert!(!dir.path().join(TX_STAGING_DIR).exists());
    assert!(!dir.path().join(TX_ACTIVE_DIR).exists());
    assert!(!dir.path().join(&rel_path).exists());
    assert_eq!(tiny.current_bytes(), 0);
}

#[test]
fn bad_streams_fail_before_activation_and_a_good_commit_follows() {
    let body = Pattern::png(2, 200_003);
    let sha = body.sha256();
    let rel_path = format!("assets/{sha}.png");
    let other_sha = Pattern::png(3, body.len).sha256();
    let limits = DesignLimits::default();

    let mut short = TestSource::new(body);
    short.declared_len = body.len + 1;
    let mut long = TestSource::new(Pattern {
        len: body.len + 1,
        ..body
    });
    long.declared_len = body.len;
    let mut failing = TestSource::new(body);
    failing.declared_len = body.len + MIB;
    failing.fails_at_end = true;
    // The short and long cases carry the digest of the matching prefix, so only the length is wrong.
    let cases = [
        ("sha256", other_sha.as_str(), TestSource::new(body)),
        ("length", sha.as_str(), short),
        ("length", sha.as_str(), long),
        ("injected read failure", sha.as_str(), failing),
    ];

    let dir = TempDir::new().expect("tempdir");
    let tx = TxManager::new(dir.path()).expect("tx manager");
    let budget = RequestMemoryBudget::new(MEMORY_CEILING);
    for (index, (expected, planned_sha, source)) in cases.into_iter().enumerate() {
        let plan = plan_of(vec![
            PlannedFileWrite {
                rel_path: "a-note.txt".to_owned(),
                contents: b"staged before the stream".to_vec(),
                ..Default::default()
            },
            streamed_write(&rel_path, planned_sha, source),
        ]);
        let err = tx
            .commit_edit_plan_with_budget(&plan, &limits, None, &budget)
            .expect_err("bad stream must fail");
        assert!(err.to_string().contains(expected), "case {index}: {err}");
        assert!(!dir.path().join(&rel_path).exists(), "case {index}");
        assert!(!dir.path().join("a-note.txt").exists(), "case {index}");
        assert_no_pending_tx(dir.path(), &tx);
        assert_eq!(budget.current_bytes(), 0, "case {index}");
    }

    let good = plan_of(vec![streamed_write(&rel_path, &sha, TestSource::new(body))]);
    tx.commit_edit_plan_with_budget(&good, &limits, None, &budget)
        .expect("good commit after failures");
    assert_plan_on_disk(dir.path(), &good);
    assert_no_pending_tx(dir.path(), &tx);
}

#[test]
fn crashed_streamed_commit_recovers_and_can_be_repeated() {
    let body = Pattern::png(4, 300_007);
    let sha = body.sha256();
    let rel_path = format!("assets/{sha}.png");
    let limits = DesignLimits::default();
    let plan = plan_of(vec![
        streamed_write(&rel_path, &sha, TestSource::new(body)),
        PlannedFileWrite {
            rel_path: "note.txt".to_owned(),
            contents: b"inline".to_vec(),
            ..Default::default()
        },
    ]);

    for (failpoint, published) in [
        (CommitFailpoint::AfterActivate, false),
        (CommitFailpoint::AfterPublishNew(0), true),
    ] {
        let dir = TempDir::new().expect("tempdir");
        let tx = TxManager::new(dir.path()).expect("tx manager");
        let budget = RequestMemoryBudget::new(MEMORY_CEILING);
        let target = dir.path().join(&rel_path);
        tx.commit_edit_plan_with_hooks_and_budget(
            &plan,
            &CommitHooks::fail_once(failpoint),
            &limits,
            None,
            &budget,
        )
        .expect_err("failpoint must abort");
        assert_eq!(target.exists(), published, "{failpoint:?}");
        assert_eq!(entry_count(&dir.path().join(TX_ACTIVE_DIR)), 1);
        assert!(matches!(
            tx.commit_edit_plan_with_budget(&plan, &limits, None, &budget),
            Err(DesignError::InterruptedTransactionPending { .. })
        ));

        let recovered = tx.recover_transactions().expect("recover");
        assert_eq!(recovered.rolled_back_active.len(), 1, "{failpoint:?}");
        assert!(recovered.conflicts_archived.is_empty(), "{failpoint:?}");
        assert!(!target.exists(), "{failpoint:?}");
        assert!(!dir.path().join("note.txt").exists(), "{failpoint:?}");
        assert_no_pending_tx(dir.path(), &tx);

        let report = tx
            .commit_edit_plan_with_budget(&plan, &limits, None, &budget)
            .expect("repeat commit");
        assert_eq!(report.applied_writes, 2, "{failpoint:?}");
        assert_plan_on_disk(dir.path(), &plan);
        assert_no_pending_tx(dir.path(), &tx);
        assert_eq!(budget.current_bytes(), 0, "{failpoint:?}");
    }
}

#[test]
fn fig_with_over_128_mib_of_images_imports_under_a_64_mib_budget() {
    let dir = TempDir::new().expect("tempdir");
    let png_path = dir.path().join("noise.png");
    write_noise_png(&png_path, 2_400);
    let png_len = fs::metadata(&png_path).expect("png metadata").len();
    let max_len = MAX_IMAGE_ENCODED_BYTES as u64;
    let patterns: Vec<Pattern> = (0..7).map(|i| Pattern::png(10 + i, max_len - i)).collect();
    let total = png_len + patterns.iter().map(|p| p.len).sum::<u64>();
    assert!(total > 128 * MIB, "fixture has only {total} image bytes");
    let fig_path = dir.path().join("large.fig");
    let digests = write_fig(&fig_path, Some(&png_path), &patterns);
    fs::remove_file(&png_path).expect("remove png");

    // Images stream from the archive, so the default limits admit it.
    let limits = DesignLimits::default();
    let budget = RequestMemoryBudget::new(MEMORY_CEILING);
    let section = FileSection::open_external(&fig_path).expect("open fig");
    let (doc, assets) =
        import_fig_source_with_budget_and_limits(FigImportSource::File(&section), &budget, &limits)
            .expect("import fig");
    assert_eq!(assets.lazy_sources.len(), digests.len());
    let budgeted = split_import_with_budget(
        &doc,
        &assets,
        &BTreeMap::new(),
        &AkDesignFormatter::new(),
        &limits,
        &budget,
    )
    .expect("plan import");
    drop((doc, assets, section));
    assert_eq!(budget.current_bytes(), budgeted.guard.reserved_bytes());

    let root = dir.path().join("project");
    fs::create_dir(&root).expect("project dir");
    let tx = TxManager::new(&root).expect("tx manager");
    let report = tx
        .commit_edit_plan_with_budget(
            &budgeted.plan,
            &limits,
            Some(&FilePrecondition::Absent),
            &budget,
        )
        .expect("commit import");
    assert_eq!(report.applied_writes, budgeted.plan.writes.len());

    let peak = budget.peak_bytes() as u64;
    assert!(peak <= 64 * MIB, "peak {peak}");
    assert!(peak < png_len, "peak {peak} means an image was resident");
    for sha in &digests {
        let rel_path = format!("assets/{sha}.png");
        let write = budgeted
            .plan
            .writes
            .iter()
            .find(|write| write.rel_path == rel_path)
            .unwrap_or_else(|| panic!("{rel_path} is not planned"));
        assert!(write.contents.is_empty() && write.stream_source.is_some());
    }
    assert_plan_on_disk(&root, &budgeted.plan);
    assert_no_pending_tx(&root, &tx);
    drop(budgeted);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn engine_imports_stream_images_larger_than_the_request_budget() {
    let limits = DesignLimits {
        max_peak_request_bytes: 24 * MIB as usize,
        ..DesignLimits::default()
    };
    let patterns: Vec<Pattern> = (0..3).map(|i| Pattern::png(20 + i, 10 * MIB)).collect();
    let dirs = [
        TempDir::new().expect("tempdir"),
        TempDir::new().expect("tempdir"),
    ];
    let fig_path = |dir: &TempDir| -> PathBuf { dir.path().join("design.fig") };
    let digests = write_fig(&fig_path(&dirs[0]), None, &patterns);
    fs::copy(fig_path(&dirs[0]), fig_path(&dirs[1])).expect("copy fig");

    for (dir, is_split) in dirs.iter().zip([false, true]) {
        let engine = DesignEngine::with_config(
            dir.path(),
            DesignEngineConfig {
                limits,
                ..DesignEngineConfig::default()
            },
        )
        .expect("engine");
        let main_file = if is_split {
            engine.split_import("design.fig").expect("split import");
            "akdesign.toml"
        } else {
            engine.import("design.fig", "home").expect("import");
            "home.akd"
        };
        assert!(dir.path().join(main_file).is_file());
        for sha in &digests {
            let path = dir.path().join(format!("assets/{sha}.png"));
            assert_eq!(&file_sha256(&path), sha);
        }
        assert_no_pending_tx(dir.path(), engine.tx());
    }
}

#[test]
fn oversized_images_are_checked_while_planning() {
    let dir = TempDir::new().expect("tempdir");
    let png_path = dir.path().join("noise.png");
    write_noise_png(&png_path, 2_100);
    let (doc, _) = build_rich_document();
    let plan = |assets: &AssetStore| {
        split_import_with_budget(
            &doc,
            assets,
            &BTreeMap::new(),
            &MockFormatter::new(),
            &DesignLimits::default(),
            &RequestMemoryBudget::new(MEMORY_CEILING),
        )
    };
    let png_store = || {
        let section = FileSection::open_external(&png_path).expect("open png");
        lazy_store(FileSource(section), "png")
    };
    plan(&png_store()).expect("a valid oversized PNG is accepted");

    let middle = fs::metadata(&png_path).expect("png metadata").len() / 2;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&png_path)
        .expect("open png for corruption");
    let mut byte = [0_u8; 1];
    file.seek(SeekFrom::Start(middle)).expect("seek");
    file.read_exact(&mut byte).expect("read byte");
    file.seek(SeekFrom::Start(middle)).expect("seek back");
    file.write_all(&[byte[0] ^ 0xff]).expect("corrupt byte");
    drop(file);
    let err = plan(&png_store()).expect_err("a corrupt oversized PNG is rejected");
    assert!(matches!(err, DesignError::Validation(_)), "{err:?}");

    for (ext, magic) in [("jpg", JPEG_MAGIC), ("bin", [0; 8])] {
        let body = Pattern {
            magic,
            seed: 5,
            len: MAX_IMAGE_ENCODED_BYTES as u64 + 1,
        };
        assert_limit(
            plan(&lazy_store(TestSource::new(body), ext)),
            "MAX_IMAGE_ENCODED_BYTES",
            MAX_IMAGE_ENCODED_BYTES,
        );
    }
}

#[test]
fn workspace_images_count_toward_files_but_not_total_bytes() {
    let (doc, _) = build_rich_document();
    let plan = |assets: &AssetStore, limits: &DesignLimits| {
        split_import_with_budget(
            &doc,
            assets,
            &BTreeMap::new(),
            &MockFormatter::new(),
            limits,
            &RequestMemoryBudget::new(MEMORY_CEILING),
        )
    };
    let commit = |plan: &EditPlan, limits: &DesignLimits| {
        let dir = TempDir::new().expect("tempdir");
        let tx = TxManager::new(dir.path()).expect("tx manager");
        let budget = RequestMemoryBudget::new(MEMORY_CEILING);
        let result = tx.commit_edit_plan_with_budget(plan, limits, None, &budget);
        if result.is_ok() {
            assert_plan_on_disk(dir.path(), plan);
        } else {
            assert!(!dir.path().join("akdesign.toml").exists());
        }
        assert_no_pending_tx(dir.path(), &tx);
        result
    };

    let defaults = DesignLimits::default();
    let base = plan(&AssetStore::new(), &defaults).expect("plan without assets");
    let base_bytes: u64 = base.plan.writes.iter().map(|w| w.planned_len()).sum();
    let exact = DesignLimits {
        max_project_total_bytes: usize::try_from(base_bytes).expect("project bytes"),
        ..defaults
    };

    let mut images = lazy_store(TestSource::new(Pattern::png(6, MIB)), "png");
    let blob = vec![7_u8; 4_096];
    let blob_sha = sha256_of(blob.as_slice());
    let blob_meta = AssetSnapshot {
        sha256: blob_sha.clone(),
        ext: "webp".to_owned(),
        width: None,
        height: None,
        byte_len: blob.len(),
    };
    images.insert(blob_sha, blob, blob_meta);
    let with_images = plan(&images, &exact).expect("images do not count toward total bytes");
    let files = with_images.plan.writes.len();
    assert_eq!(files, base.plan.writes.len() + 2);
    commit(&with_images.plan, &exact).expect("commit images over the byte total");

    let fewer_files = DesignLimits {
        max_project_files: files - 1,
        ..exact
    };
    assert_limit(plan(&images, &fewer_files), "MAX_PROJECT_FILES", files - 1);
    assert_limit(
        commit(&with_images.plan, &fewer_files),
        "MAX_PROJECT_FILES",
        files - 1,
    );

    let binary = lazy_store(TestSource::new(Pattern::png(7, 1)), "bin");
    assert_limit(
        plan(&binary, &exact),
        "MAX_PROJECT_TOTAL_BYTES",
        exact.max_project_total_bytes,
    );
    let with_binary = plan(&binary, &defaults).expect("small binary fits the default limits");
    assert_limit(
        commit(&with_binary.plan, &exact),
        "MAX_PROJECT_TOTAL_BYTES",
        exact.max_project_total_bytes,
    );
}
