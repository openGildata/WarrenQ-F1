//! Local spill store for oversized tool output.
//!
//! Text that exceeds a tool's model-visible budget is written here, scoped to
//! one thread, so the model can page through the full content with a follow-up
//! tool call instead of re-running the original command. The store is plain
//! files under one root directory:
//!
//! ```text
//! {root}/{scope}/{output_id}.txt          text payload
//! {root}/{scope}/{output_id}.json         jy-table payload (stage 3)
//! {root}/{scope}/{output_id}.meta.json    index record, written last
//! ```
//!
//! Reads are three-state (`Hit` / `Expired` / `Miss`); an id that belongs to a
//! different scope is a `Miss`, mirroring the isolation semantics the JY cache
//! already used.

use std::collections::HashSet;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// Default retention for a spilled output, in minutes.
pub const DEFAULT_TTL_MINUTES: u64 = 30;
/// Upper bound accepted for a caller-supplied TTL, in minutes.
pub const MAX_TTL_MINUTES: u64 = 1440;
/// Maximum number of spilled outputs kept per scope.
pub const MAX_ENTRIES_PER_SCOPE: usize = 50;
/// Total byte budget kept per scope.
pub const MAX_BYTES_PER_SCOPE: u64 = 256 * 1024 * 1024;
/// Per-output write cap; content beyond it is dropped and flagged.
pub const MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Default page size for follow-up reads.
pub const DEFAULT_VIEW_MAX_LINES: usize = 200;
/// Default byte cap for one follow-up read.
pub const DEFAULT_VIEW_MAX_BYTES: usize = 16 * 1024;
/// Hard ceiling for one follow-up read.
pub const MAX_VIEW_MAX_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpillKind {
    Text,
    JyTable,
}

impl SpillKind {
    fn prefix(self) -> &'static str {
        match self {
            SpillKind::Text => "out",
            SpillKind::JyTable => "jy",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            SpillKind::Text => "txt",
            SpillKind::JyTable => "json",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SpillKind::Text => "text",
            SpillKind::JyTable => "jy-table",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "jy-table" | "jy_table" | "jy" => SpillKind::JyTable,
            _ => SpillKind::Text,
        }
    }
}

/// Optional producer metadata stored alongside the generic index fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpillExtraMeta {
    pub parent_cache_id: Option<String>,
    pub query: Option<String>,
    pub rows: Option<u64>,
    pub cols: Option<u64>,
    pub columns: Vec<String>,
}

/// Index record persisted next to every spilled payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillMeta {
    pub output_id: String,
    pub thread_id: String,
    pub kind: SpillKind,
    pub tool: Option<String>,
    pub call_id: Option<String>,
    pub created_ms: u64,
    pub expires_ms: u64,
    pub ttl_minutes: u64,
    pub bytes: u64,
    pub lines: u64,
    pub last_used_ms: u64,
    /// True when the payload hit the per-output write cap and was cut short.
    pub truncated: bool,
    pub parent_cache_id: Option<String>,
    pub query: Option<String>,
    pub rows: Option<u64>,
    pub cols: Option<u64>,
    pub columns: Vec<String>,
}

impl SpillMeta {
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms > self.expires_ms
    }

    pub fn remain_minutes(&self, now_ms: u64) -> u64 {
        self.expires_ms.saturating_sub(now_ms) / 60_000
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "output_id": self.output_id,
            "thread_id": self.thread_id,
            "kind": self.kind.as_str(),
            "tool": self.tool,
            "call_id": self.call_id,
            "created_ms": self.created_ms,
            "expires_ms": self.expires_ms,
            "ttl_minutes": self.ttl_minutes,
            "bytes": self.bytes,
            "lines": self.lines,
            "last_used_ms": self.last_used_ms,
            "truncated": self.truncated,
            "parent_cache_id": self.parent_cache_id,
            "query": self.query,
            "rows": self.rows,
            "cols": self.cols,
            "columns": self.columns,
        })
    }

    fn from_json(value: &serde_json::Value) -> Option<Self> {
        let output_id = value.get("output_id")?.as_str()?.to_string();
        let thread_id = value
            .get("thread_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let kind = SpillKind::parse(
            value
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default(),
        );
        let columns = value
            .get("columns")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            output_id,
            thread_id,
            kind,
            tool: string_field(value, "tool"),
            call_id: string_field(value, "call_id"),
            created_ms: u64_field(value, "created_ms"),
            expires_ms: u64_field(value, "expires_ms"),
            ttl_minutes: u64_field(value, "ttl_minutes"),
            bytes: u64_field(value, "bytes"),
            lines: u64_field(value, "lines"),
            last_used_ms: u64_field(value, "last_used_ms"),
            truncated: value
                .get("truncated")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            parent_cache_id: string_field(value, "parent_cache_id"),
            query: string_field(value, "query"),
            rows: value.get("rows").and_then(serde_json::Value::as_u64),
            cols: value.get("cols").and_then(serde_json::Value::as_u64),
            columns,
        })
    }
}

fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string)
}

fn u64_field(value: &serde_json::Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
}

/// Three-state result of a scoped lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpillLookup {
    Hit(SpillMeta),
    Expired(SpillMeta),
    Miss,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpilledBytes {
    pub meta: SpillMeta,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpillBytesLookup {
    Hit(SpilledBytes),
    Expired(SpillMeta),
    Miss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Lines,
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewRequest {
    pub mode: ViewMode,
    pub start_line: usize,
    pub max_lines: usize,
    pub max_bytes: usize,
    /// Optional substring filter; when set, matching lines are returned.
    pub pattern: Option<String>,
}

impl Default for ViewRequest {
    fn default() -> Self {
        Self {
            mode: ViewMode::Lines,
            start_line: 1,
            max_lines: DEFAULT_VIEW_MAX_LINES,
            max_bytes: DEFAULT_VIEW_MAX_BYTES,
            pattern: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewPage {
    pub meta: SpillMeta,
    pub lines: Vec<(usize, String)>,
    pub first_line: Option<usize>,
    pub last_line: Option<usize>,
    pub total_lines: u64,
    pub remaining_lines: u64,
    pub lossy_utf8: bool,
    pub line_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewLookup {
    Hit(ViewPage),
    Expired(SpillMeta),
    Miss,
}

/// File-backed spill store rooted at one directory.
#[derive(Debug, Clone)]
pub struct ToolOutputStore {
    root: PathBuf,
    max_entries_per_scope: usize,
    max_bytes_per_scope: u64,
    max_output_bytes: u64,
}

impl ToolOutputStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            max_entries_per_scope: MAX_ENTRIES_PER_SCOPE,
            max_bytes_per_scope: MAX_BYTES_PER_SCOPE,
            max_output_bytes: MAX_OUTPUT_BYTES,
        }
    }

    pub fn with_limits(
        root: impl Into<PathBuf>,
        max_entries_per_scope: usize,
        max_bytes_per_scope: u64,
        max_output_bytes: u64,
    ) -> Self {
        Self {
            root: root.into(),
            max_entries_per_scope: max_entries_per_scope.max(1),
            max_bytes_per_scope,
            max_output_bytes,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Stores `bytes` as one spilled output and returns its index record.
    pub fn put_bytes(
        &self,
        scope: &str,
        kind: SpillKind,
        tool: Option<String>,
        call_id: Option<String>,
        bytes: &[u8],
        ttl_minutes: Option<u64>,
    ) -> std::io::Result<SpillMeta> {
        self.put_bytes_with_extra(
            scope,
            kind,
            tool,
            call_id,
            bytes,
            ttl_minutes,
            SpillExtraMeta::default(),
        )
    }

    /// Stores `bytes` with producer metadata (parent/query/table shape).
    #[allow(clippy::too_many_arguments)]
    pub fn put_bytes_with_extra(
        &self,
        scope: &str,
        kind: SpillKind,
        tool: Option<String>,
        call_id: Option<String>,
        bytes: &[u8],
        ttl_minutes: Option<u64>,
        extra: SpillExtraMeta,
    ) -> std::io::Result<SpillMeta> {
        let now = now_ms();
        let output_id = self.fresh_output_id(scope, kind, now)?;
        self.put_with_id(
            scope,
            kind,
            tool,
            call_id,
            ttl_minutes,
            extra,
            output_id,
            bytes,
            now,
        )
    }

    /// Stores a payload built from the freshly allocated output id, so the
    /// payload itself can embed its own id (for example a JY table's meta).
    #[allow(clippy::too_many_arguments)]
    pub fn put_generated_with_extra<F>(
        &self,
        scope: &str,
        kind: SpillKind,
        tool: Option<String>,
        call_id: Option<String>,
        ttl_minutes: Option<u64>,
        extra: SpillExtraMeta,
        build_payload: F,
    ) -> std::io::Result<SpillMeta>
    where
        F: FnOnce(&str) -> Vec<u8>,
    {
        let now = now_ms();
        let output_id = self.fresh_output_id(scope, kind, now)?;
        let payload = build_payload(&output_id);
        self.put_with_id(
            scope,
            kind,
            tool,
            call_id,
            ttl_minutes,
            extra,
            output_id,
            &payload,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn put_with_id(
        &self,
        scope: &str,
        kind: SpillKind,
        tool: Option<String>,
        call_id: Option<String>,
        ttl_minutes: Option<u64>,
        extra: SpillExtraMeta,
        output_id: String,
        bytes: &[u8],
        now: u64,
    ) -> std::io::Result<SpillMeta> {
        let ttl = clamp_ttl(ttl_minutes);
        let keep = bytes
            .len()
            .min(usize::try_from(self.max_output_bytes).unwrap_or(usize::MAX));
        let payload = &bytes[..keep];
        let meta = SpillMeta {
            output_id,
            thread_id: scope.to_string(),
            kind,
            tool,
            call_id,
            created_ms: now,
            expires_ms: now.saturating_add(ttl.saturating_mul(60_000)),
            ttl_minutes: ttl,
            bytes: u64::try_from(payload.len()).unwrap_or(u64::MAX),
            lines: count_lines(payload),
            last_used_ms: now,
            truncated: keep < bytes.len(),
            parent_cache_id: extra.parent_cache_id,
            query: extra.query,
            rows: extra.rows,
            cols: extra.cols,
            columns: extra.columns,
        };
        let dir = self.scope_dir(scope)?;
        write_atomic(&dir.join(data_file_name(&meta)), payload)?;
        self.write_meta(&dir, &meta)?;
        let _ = self.evict_scope(scope, now);
        Ok(meta)
    }

    /// Absolute path of a spilled payload file inside its scope directory.
    pub fn data_path(&self, scope: &str, meta: &SpillMeta) -> PathBuf {
        self.root.join(scope).join(data_file_name(meta))
    }

    /// Companion TSV sidecar path for a table payload (`{output_id}.tsv`).
    pub fn tsv_sidecar_path(&self, scope: &str, meta: &SpillMeta) -> PathBuf {
        self.root
            .join(scope)
            .join(format!("{}.tsv", meta.output_id))
    }

    pub fn put_text(
        &self,
        scope: &str,
        tool: Option<String>,
        call_id: Option<String>,
        text: &str,
        ttl_minutes: Option<u64>,
    ) -> std::io::Result<SpillMeta> {
        self.put_bytes(
            scope,
            SpillKind::Text,
            tool,
            call_id,
            text.as_bytes(),
            ttl_minutes,
        )
    }

    /// Opens a streaming writer; the output becomes visible at `finalize`.
    pub fn writer(
        &self,
        scope: &str,
        kind: SpillKind,
        tool: Option<String>,
        call_id: Option<String>,
        ttl_minutes: Option<u64>,
    ) -> std::io::Result<SpillWriter> {
        let now = now_ms();
        let dir = self.scope_dir(scope)?;
        let output_id = self.fresh_output_id(scope, kind, now)?;
        let temp_path = temp_path(&dir);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        Ok(SpillWriter {
            store: self.clone(),
            scope: scope.to_string(),
            kind,
            tool,
            call_id,
            ttl_minutes: clamp_ttl(ttl_minutes),
            output_id,
            temp_path,
            file,
            bytes_written: 0,
            newline_count: 0,
            last_byte: None,
            truncated: false,
            finalized: false,
        })
    }

    pub fn get_meta(&self, scope: &str, output_id: &str) -> std::io::Result<SpillLookup> {
        Ok(match self.lookup_meta(scope, output_id, now_ms()) {
            LookupMeta::Found(mut meta) => {
                let now = now_ms();
                if meta.is_expired(now) {
                    SpillLookup::Expired(*meta)
                } else {
                    meta.last_used_ms = now;
                    if let Ok(dir) = self.scope_dir(scope) {
                        let _ = self.write_meta(&dir, &meta);
                    }
                    SpillLookup::Hit(*meta)
                }
            }
            LookupMeta::Miss => SpillLookup::Miss,
        })
    }

    pub fn lookup_bytes(&self, scope: &str, output_id: &str) -> std::io::Result<SpillBytesLookup> {
        let meta = match self.get_meta(scope, output_id)? {
            SpillLookup::Hit(meta) => meta,
            SpillLookup::Expired(meta) => return Ok(SpillBytesLookup::Expired(meta)),
            SpillLookup::Miss => return Ok(SpillBytesLookup::Miss),
        };
        let dir = self.scope_dir(scope)?;
        let bytes = match std::fs::read(dir.join(data_file_name(&meta))) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SpillBytesLookup::Miss);
            }
            Err(err) => return Err(err),
        };
        Ok(SpillBytesLookup::Hit(SpilledBytes { meta, bytes }))
    }

    pub fn read_page(
        &self,
        scope: &str,
        output_id: &str,
        request: &ViewRequest,
    ) -> std::io::Result<ViewLookup> {
        let spilled = match self.lookup_bytes(scope, output_id)? {
            SpillBytesLookup::Hit(spilled) => spilled,
            SpillBytesLookup::Expired(meta) => return Ok(ViewLookup::Expired(meta)),
            SpillBytesLookup::Miss => return Ok(ViewLookup::Miss),
        };
        Ok(ViewLookup::Hit(build_view_page(spilled, request)))
    }

    /// Lists one scope newest-first; expired entries only when asked.
    pub fn list(&self, scope: &str, include_expired: bool) -> std::io::Result<Vec<SpillMeta>> {
        if !is_valid_scope(scope) {
            return Ok(Vec::new());
        }
        let dir = self.root.join(scope);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let now = now_ms();
        let mut metas = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !name.ends_with(".meta.json") {
                continue;
            }
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) else {
                continue;
            };
            let Some(meta) = SpillMeta::from_json(&value) else {
                continue;
            };
            if meta.thread_id != scope {
                continue;
            }
            if !include_expired && meta.is_expired(now) {
                continue;
            }
            metas.push(meta);
        }
        metas.sort_by(|a, b| {
            b.created_ms
                .cmp(&a.created_ms)
                .then_with(|| b.output_id.cmp(&a.output_id))
        });
        Ok(metas)
    }

    /// Deletes one output, or every expired output in the scope when `None`.
    pub fn delete(&self, scope: &str, output_id: Option<&str>) -> std::io::Result<usize> {
        let dir = self.root.join(scope);
        match output_id {
            Some(output_id) => {
                if !is_valid_output_id(output_id) {
                    return Ok(0);
                }
                let meta = match self.lookup_meta(scope, output_id, now_ms()) {
                    LookupMeta::Found(meta) => *meta,
                    LookupMeta::Miss => return Ok(0),
                };
                remove_output_files(&dir, &meta);
                Ok(1)
            }
            None => {
                let now = now_ms();
                let mut removed = 0usize;
                for meta in self.list(scope, true)? {
                    if meta.is_expired(now) {
                        remove_output_files(&dir, &meta);
                        removed += 1;
                    }
                }
                Ok(removed)
            }
        }
    }

    pub fn cleanup_expired(&self, scope: &str) -> std::io::Result<usize> {
        self.delete(scope, None)
    }

    fn scope_dir(&self, scope: &str) -> std::io::Result<PathBuf> {
        if !is_valid_scope(scope) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid spill scope",
            ));
        }
        let dir = self.root.join(scope);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn fresh_output_id(
        &self,
        scope: &str,
        kind: SpillKind,
        now_ms: u64,
    ) -> std::io::Result<String> {
        let dir = self.root.join(scope);
        for _ in 0..16 {
            let id = format!("{}-{}-{}", kind.prefix(), base36(now_ms), rand_token(4));
            let data = dir.join(format!("{id}.{}", kind.extension()));
            let meta = dir.join(format!("{id}.meta.json"));
            if !data.exists() && !meta.exists() {
                return Ok(id);
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate a unique spill output id",
        ))
    }

    fn write_meta(&self, dir: &Path, meta: &SpillMeta) -> std::io::Result<()> {
        let raw = serde_json::to_vec(&meta.to_json()).map_err(std::io::Error::other)?;
        write_atomic(&dir.join(format!("{}.meta.json", meta.output_id)), &raw)
    }

    fn lookup_meta(&self, scope: &str, output_id: &str, now_ms: u64) -> LookupMeta {
        let _ = now_ms;
        if !is_valid_scope(scope) || !is_valid_output_id(output_id) {
            return LookupMeta::Miss;
        }
        let path = self.root.join(scope).join(format!("{output_id}.meta.json"));
        let Ok(raw) = std::fs::read(&path) else {
            return LookupMeta::Miss;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) else {
            return LookupMeta::Miss;
        };
        let Some(meta) = SpillMeta::from_json(&value) else {
            return LookupMeta::Miss;
        };
        if meta.thread_id != scope || meta.output_id != output_id {
            return LookupMeta::Miss;
        }
        LookupMeta::Found(Box::new(meta))
    }

    fn evict_scope(&self, scope: &str, now_ms: u64) -> std::io::Result<usize> {
        let mut metas = self.list(scope, true)?;
        let mut removed = 0usize;
        // Expired first, then least-recently-used; deterministic tie-breaks.
        metas.sort_by(|a, b| {
            let a_expired = a.is_expired(now_ms);
            let b_expired = b.is_expired(now_ms);
            b_expired
                .cmp(&a_expired)
                .then_with(|| a.last_used_ms.cmp(&b.last_used_ms))
                .then_with(|| a.created_ms.cmp(&b.created_ms))
                .then_with(|| a.output_id.cmp(&b.output_id))
        });
        let dir = self.root.join(scope);
        let mut keep_count = metas.len();
        let mut keep_bytes: u64 = metas.iter().map(|meta| meta.bytes).sum();
        let mut seen: HashSet<&str> = HashSet::new();
        for meta in &metas {
            if !seen.insert(meta.output_id.as_str()) {
                continue;
            }
            let over_count = keep_count > self.max_entries_per_scope;
            let over_bytes = keep_bytes > self.max_bytes_per_scope;
            if over_count || over_bytes {
                remove_output_files(&dir, meta);
                keep_count -= 1;
                keep_bytes = keep_bytes.saturating_sub(meta.bytes);
                removed += 1;
            }
        }
        Ok(removed)
    }
}

enum LookupMeta {
    Found(Box<SpillMeta>),
    Miss,
}

/// Streaming spill writer used by producers that overflow gradually.
pub struct SpillWriter {
    store: ToolOutputStore,
    scope: String,
    kind: SpillKind,
    tool: Option<String>,
    call_id: Option<String>,
    ttl_minutes: u64,
    output_id: String,
    temp_path: PathBuf,
    file: File,
    bytes_written: u64,
    newline_count: u64,
    last_byte: Option<u8>,
    truncated: bool,
    finalized: bool,
}

impl SpillWriter {
    pub fn output_id(&self) -> &str {
        &self.output_id
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn write_chunk(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
        if chunk.is_empty() {
            return Ok(0);
        }
        let remaining = self
            .store
            .max_output_bytes
            .saturating_sub(self.bytes_written);
        let allowed = (chunk.len() as u64).min(remaining);
        let allowed_usize = usize::try_from(allowed).unwrap_or(0);
        let slice = &chunk[..allowed_usize];
        if !slice.is_empty() {
            self.file.write_all(slice)?;
            self.newline_count +=
                u64::try_from(slice.iter().filter(|b| **b == b'\n').count()).unwrap_or(u64::MAX);
            self.last_byte = slice.last().copied();
            self.bytes_written += allowed;
        }
        if allowed < chunk.len() as u64 {
            self.truncated = true;
        }
        Ok(allowed_usize)
    }

    pub fn finalize(mut self) -> std::io::Result<SpillMeta> {
        self.file.sync_all()?;
        let now = now_ms();
        let lines = if self.bytes_written == 0 {
            0
        } else if self.last_byte == Some(b'\n') {
            self.newline_count
        } else {
            self.newline_count + 1
        };
        let meta = SpillMeta {
            output_id: self.output_id.clone(),
            thread_id: self.scope.clone(),
            kind: self.kind,
            tool: self.tool.clone(),
            call_id: self.call_id.clone(),
            created_ms: now,
            expires_ms: now.saturating_add(self.ttl_minutes.saturating_mul(60_000)),
            ttl_minutes: self.ttl_minutes,
            bytes: self.bytes_written,
            lines,
            last_used_ms: now,
            truncated: self.truncated,
            parent_cache_id: None,
            query: None,
            rows: None,
            cols: None,
            columns: Vec::new(),
        };
        let dir = self.store.scope_dir(&self.scope)?;
        rename_replace(&self.temp_path, &dir.join(data_file_name(&meta)))?;
        self.finalized = true;
        self.store.write_meta(&dir, &meta)?;
        let _ = self.store.evict_scope(&self.scope, now);
        Ok(meta)
    }
}

impl Drop for SpillWriter {
    fn drop(&mut self) {
        if !self.finalized {
            let _ = std::fs::remove_file(&self.temp_path);
        }
    }
}

fn build_view_page(spilled: SpilledBytes, request: &ViewRequest) -> ViewPage {
    let SpilledBytes { meta, bytes } = spilled;
    let lossy_utf8 = std::str::from_utf8(&bytes).is_err();
    let raw_lines = split_lines(&bytes);
    let total_lines = raw_lines.len() as u64;
    let max_lines = request.max_lines.clamp(1, 10_000);
    let max_bytes = request.max_bytes.clamp(1, MAX_VIEW_MAX_BYTES);
    let mut selected: Vec<(usize, String)> = Vec::new();
    let mut used_bytes = 0usize;
    let mut line_truncated = false;
    let mut examined_end = 0usize;

    let line_to_string = |raw: &[u8]| -> String {
        let stripped = raw.strip_suffix(b"\r").unwrap_or(raw);
        String::from_utf8_lossy(stripped).into_owned()
    };
    let fits = |line: &str, used: usize| -> bool {
        let extra = if used == 0 {
            line.len()
        } else {
            line.len() + 1
        };
        used.saturating_add(extra) <= max_bytes
    };

    if let Some(pattern) = request
        .pattern
        .as_deref()
        .filter(|pattern| !pattern.is_empty())
    {
        let start_idx = request.start_line.saturating_sub(1).min(raw_lines.len());
        for (idx, raw) in raw_lines.iter().enumerate().skip(start_idx) {
            examined_end = idx + 1;
            let line = line_to_string(raw);
            if !line.contains(pattern) {
                continue;
            }
            if fits(&line, used_bytes) {
                used_bytes += if used_bytes == 0 {
                    line.len()
                } else {
                    line.len() + 1
                };
                selected.push((idx + 1, line));
            } else if selected.is_empty() {
                let prefix = truncate_to_bytes(&line, max_bytes);
                line_truncated = prefix.len() < line.len();
                selected.push((idx + 1, prefix));
            }
            if selected.len() >= max_lines || used_bytes >= max_bytes {
                break;
            }
        }
    } else if request.mode == ViewMode::Tail {
        let mut collected: Vec<(usize, String)> = Vec::new();
        for idx in (0..raw_lines.len()).rev() {
            let line = line_to_string(raw_lines[idx]);
            if collected.len() < max_lines && fits(&line, used_bytes) {
                used_bytes += if used_bytes == 0 {
                    line.len()
                } else {
                    line.len() + 1
                };
                collected.push((idx + 1, line));
                continue;
            }
            if collected.is_empty() {
                // One huge final line: keep its tail within the byte cap.
                let suffix = suffix_to_bytes(&line, max_bytes);
                line_truncated = suffix.len() < line.len();
                collected.push((idx + 1, suffix));
            }
            break;
        }
        collected.reverse();
        selected = collected;
        examined_end = raw_lines.len();
    } else {
        let start_idx = request.start_line.saturating_sub(1).min(raw_lines.len());
        for (offset, raw) in raw_lines.iter().enumerate().skip(start_idx) {
            examined_end = offset + 1;
            let line = line_to_string(raw);
            if fits(&line, used_bytes) {
                used_bytes += if used_bytes == 0 {
                    line.len()
                } else {
                    line.len() + 1
                };
                selected.push((offset + 1, line));
            } else if selected.is_empty() {
                let prefix = truncate_to_bytes(&line, max_bytes);
                line_truncated = prefix.len() < line.len();
                selected.push((offset + 1, prefix));
                break;
            } else {
                // Stop before this line; it was not examined into the page.
                examined_end = offset;
                break;
            }
            if selected.len() >= max_lines {
                break;
            }
        }
    }

    let first_line = selected.first().map(|(number, _)| *number);
    let last_line = selected.last().map(|(number, _)| *number);
    let remaining_lines = if request.pattern.is_some() {
        total_lines.saturating_sub(examined_end as u64)
    } else if request.mode == ViewMode::Tail {
        first_line.map_or(total_lines, |first| (first as u64).saturating_sub(1))
    } else {
        total_lines.saturating_sub(examined_end as u64)
    };
    ViewPage {
        meta,
        lines: selected,
        first_line,
        last_line,
        total_lines,
        remaining_lines,
        lossy_utf8,
        line_truncated,
    }
}

fn split_lines(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    if bytes.last() == Some(&b'\n') {
        lines.pop();
    }
    lines
}

pub fn count_lines(bytes: &[u8]) -> u64 {
    if bytes.is_empty() {
        return 0;
    }
    let newlines = bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
    if bytes.last() == Some(&b'\n') {
        newlines
    } else {
        newlines + 1
    }
}

fn truncate_to_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let end = text.floor_char_boundary(max_bytes);
    text[..end].to_string()
}

fn suffix_to_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let start = text.ceil_char_boundary(text.len().saturating_sub(max_bytes));
    text[start..].to_string()
}

fn data_file_name(meta: &SpillMeta) -> String {
    format!("{}.{}", meta.output_id, meta.kind.extension())
}

fn remove_output_files(dir: &Path, meta: &SpillMeta) {
    let base = dir.join(&meta.output_id);
    let _ = std::fs::remove_file(dir.join(data_file_name(meta)));
    let _ = std::fs::remove_file(dir.join(format!("{}.meta.json", meta.output_id)));
    let _ = std::fs::remove_file(PathBuf::from(format!("{}.tsv", base.display())));
}

fn clamp_ttl(ttl_minutes: Option<u64>) -> u64 {
    ttl_minutes
        .unwrap_or(DEFAULT_TTL_MINUTES)
        .clamp(1, MAX_TTL_MINUTES)
}

pub fn is_valid_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= 128
        && scope
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub fn is_valid_output_id(output_id: &str) -> bool {
    (3..=128).contains(&output_id.len())
        && output_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn base36(mut number: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if number == 0 {
        return "0".to_string();
    }
    let mut out = String::new();
    while number > 0 {
        let idx = usize::try_from(number % 36).unwrap_or(0);
        if let Some(digit) = DIGITS.get(idx) {
            out.push(char::from(*digit));
        }
        number /= 36;
    }
    out.chars().rev().collect()
}

fn rand_token(len: usize) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
    const CHARS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut value = nanos ^ SEQ.fetch_add(0x2545_f491_4f6c_dd1d, Ordering::Relaxed);
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        value = value
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let idx = usize::try_from((value >> 33) % 36).unwrap_or(0);
        if let Some(ch) = CHARS.get(idx) {
            out.push(char::from(*ch));
        }
    }
    out
}

fn temp_path(dir: &Path) -> PathBuf {
    dir.join(format!(".tmp-{}-{}", std::process::id(), rand_token(10)))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "atomic write path has no parent",
        ));
    };
    std::fs::create_dir_all(parent)?;
    for _ in 0..8 {
        let temp = temp_path(parent);
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        };
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match rename_replace(&temp, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let _ = std::fs::remove_file(&temp);
                return Err(err);
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a temporary spill file",
    ))
}

fn rename_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Windows rename cannot always replace an existing destination.
            let _ = std::fs::remove_file(to);
            std::fs::rename(from, to)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "codex-spill-test-{label}-{}-{}",
            std::process::id(),
            rand_token(8)
        ));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn text_lines(count: usize) -> String {
        (1..=count)
            .map(|number| format!("line-{number}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn put_text_roundtrips_and_is_scoped() -> std::io::Result<()> {
        let root = test_root("roundtrip");
        let store = ToolOutputStore::new(&root);
        let meta = store.put_text(
            "thread-a",
            Some("sample-tool".to_string()),
            Some("call-1".to_string()),
            &text_lines(10),
            None,
        )?;
        assert_eq!(meta.bytes, text_lines(10).len() as u64);
        assert_eq!(meta.lines, 10);
        assert!(is_valid_output_id(&meta.output_id));

        let hit = store.lookup_bytes("thread-a", &meta.output_id)?;
        match hit {
            SpillBytesLookup::Hit(spilled) => {
                assert_eq!(spilled.bytes, text_lines(10).as_bytes());
                assert_eq!(spilled.meta.output_id, meta.output_id);
            }
            other => panic!("expected Hit, got {other:?}"),
        }
        assert_eq!(
            store.lookup_bytes("thread-b", &meta.output_id)?,
            SpillBytesLookup::Miss
        );
        assert_eq!(
            store.lookup_bytes("thread-a", "../escape")?,
            SpillBytesLookup::Miss
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn expired_entries_are_reported_and_excluded_from_list() -> std::io::Result<()> {
        let root = test_root("expired");
        let store = ToolOutputStore::new(&root);
        let meta = store.put_text("thread-a", None, None, "hello", None)?;
        let meta_path = root
            .join("thread-a")
            .join(format!("{}.meta.json", meta.output_id));
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&meta_path)?).map_err(std::io::Error::other)?;
        if let Some(object) = value.as_object_mut() {
            object.insert("expires_ms".to_string(), serde_json::json!(1));
        }
        std::fs::write(
            &meta_path,
            serde_json::to_vec(&value).map_err(std::io::Error::other)?,
        )?;

        match store.get_meta("thread-a", &meta.output_id)? {
            SpillLookup::Expired(expired) => {
                assert_eq!(expired.output_id, meta.output_id);
            }
            other => panic!("expected Expired, got {other:?}"),
        }
        assert!(store.list("thread-a", false)?.is_empty());
        assert_eq!(store.list("thread-a", true)?.len(), 1);
        assert_eq!(store.cleanup_expired("thread-a")?, 1);
        assert_eq!(
            store.get_meta("thread-a", &meta.output_id)?,
            SpillLookup::Miss
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn eviction_keeps_newest_entries() -> std::io::Result<()> {
        let root = test_root("evict");
        let store = ToolOutputStore::with_limits(&root, 2, MAX_BYTES_PER_SCOPE, MAX_OUTPUT_BYTES);
        let mut ids = Vec::new();
        for index in 0..3 {
            let meta = store.put_text("thread-a", None, None, &format!("payload-{index}"), None)?;
            ids.push(meta.output_id);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(store.get_meta("thread-a", &ids[0])?, SpillLookup::Miss);
        let listed = store.list("thread-a", true)?;
        assert_eq!(listed.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn put_generated_with_extra_embeds_id_and_keeps_meta() -> std::io::Result<()> {
        let root = test_root("generated");
        let store = ToolOutputStore::new(&root);
        let meta = store.put_generated_with_extra(
            "thread-a",
            SpillKind::JyTable,
            Some("JY-FinQuery".to_string()),
            None,
            Some(45),
            SpillExtraMeta {
                parent_cache_id: Some("jy-parent1".to_string()),
                query: Some("茅台营收".to_string()),
                rows: Some(2),
                cols: Some(2),
                columns: vec!["证券简称".to_string(), "净利润".to_string()],
            },
            |output_id| {
                serde_json::json!({
                    "header": ["证券简称", "净利润"],
                    "rows": [["贵州茅台", "862亿"]],
                    "meta": { "cacheId": output_id },
                })
                .to_string()
                .into_bytes()
            },
        )?;
        assert!(meta.output_id.starts_with("jy-"), "id={}", meta.output_id);
        assert_eq!(meta.ttl_minutes, 45);
        assert_eq!(meta.parent_cache_id.as_deref(), Some("jy-parent1"));
        assert_eq!(meta.rows, Some(2));
        assert_eq!(meta.columns.len(), 2);

        let data_path = store.data_path("thread-a", &meta);
        assert!(data_path.ends_with(format!("{}.json", meta.output_id)));
        assert!(data_path.exists());
        let tsv_path = store.tsv_sidecar_path("thread-a", &meta);
        assert!(tsv_path.ends_with(format!("{}.tsv", meta.output_id)));

        let payload: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&data_path)?).map_err(std::io::Error::other)?;
        assert_eq!(
            payload.get("meta").and_then(|m| m.get("cacheId")),
            Some(&serde_json::Value::String(meta.output_id.clone()))
        );

        // Persisted meta round-trips the extra fields.
        match store.get_meta("thread-a", &meta.output_id)? {
            SpillLookup::Hit(found) => {
                assert_eq!(found.query.as_deref(), Some("茅台营收"));
                assert_eq!(found.parent_cache_id.as_deref(), Some("jy-parent1"));
            }
            other => panic!("expected Hit, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn writer_streams_chunks_and_marks_truncation() -> std::io::Result<()> {
        let root = test_root("writer");
        let store = ToolOutputStore::with_limits(&root, 50, MAX_BYTES_PER_SCOPE, 5);
        let mut writer = store.writer(
            "thread-a",
            SpillKind::Text,
            Some("exec_command".to_string()),
            Some("call-9".to_string()),
            None,
        )?;
        let id = writer.output_id().to_string();
        assert!(is_valid_output_id(&id));
        assert_eq!(writer.write_chunk(b"ab\ncd")?, 5);
        assert_eq!(writer.write_chunk(b"efghij")?, 0);
        let meta = writer.finalize()?;
        assert_eq!(meta.output_id, id);
        assert_eq!(meta.bytes, 5);
        assert_eq!(meta.lines, 2);
        assert!(meta.truncated);
        match store.lookup_bytes("thread-a", &id)? {
            SpillBytesLookup::Hit(spilled) => assert_eq!(spilled.bytes, b"ab\ncd"),
            other => panic!("expected Hit, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn read_page_supports_lines_tail_and_pattern() -> std::io::Result<()> {
        let root = test_root("page");
        let store = ToolOutputStore::new(&root);
        let meta = store.put_text("thread-a", None, None, &text_lines(10), None)?;

        let page = match store.read_page(
            "thread-a",
            &meta.output_id,
            &ViewRequest {
                start_line: 3,
                max_lines: 2,
                ..ViewRequest::default()
            },
        )? {
            ViewLookup::Hit(page) => page,
            other => panic!("expected Hit, got {other:?}"),
        };
        assert_eq!(page.first_line, Some(3));
        assert_eq!(page.last_line, Some(4));
        assert_eq!(page.remaining_lines, 6);
        assert_eq!(page.lines.len(), 2);

        let tail = match store.read_page(
            "thread-a",
            &meta.output_id,
            &ViewRequest {
                mode: ViewMode::Tail,
                max_lines: 3,
                ..ViewRequest::default()
            },
        )? {
            ViewLookup::Hit(page) => page,
            other => panic!("expected Hit, got {other:?}"),
        };
        assert_eq!(tail.first_line, Some(8));
        assert_eq!(tail.last_line, Some(10));
        assert_eq!(tail.remaining_lines, 7);

        let matched = match store.read_page(
            "thread-a",
            &meta.output_id,
            &ViewRequest {
                pattern: Some("line-7".to_string()),
                ..ViewRequest::default()
            },
        )? {
            ViewLookup::Hit(page) => page,
            other => panic!("expected Hit, got {other:?}"),
        };
        assert_eq!(matched.lines.len(), 1);
        assert_eq!(matched.first_line, Some(7));

        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
