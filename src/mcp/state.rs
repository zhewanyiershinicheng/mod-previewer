use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::editor::ModEditSession;
use crate::mod_loader::{load_mod_from_path, LoadedMod};

const MAX_CACHED_MODS: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    is_dir: bool,
    size_sum: u64,
    entry_count: usize,
    max_mtime_nanos: u128,
}

impl FileFingerprint {
    fn compute(path: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(path) else {
            return Self {
                is_dir: false,
                size_sum: 0,
                entry_count: 0,
                max_mtime_nanos: 0,
            };
        };
        let to_nanos = |m: &std::fs::Metadata| -> u128 {
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        };
        if !meta.is_dir() {
            return Self {
                is_dir: false,
                size_sum: meta.len(),
                entry_count: 1,
                max_mtime_nanos: to_nanos(&meta),
            };
        }

        let mut size_sum = 0u64;
        let mut entry_count = 0usize;
        let mut max_mtime = to_nanos(&meta);
        if let Ok(rd) = std::fs::read_dir(path) {
            for ent in rd.flatten() {
                if let Ok(em) = ent.metadata() {
                    entry_count += 1;
                    size_sum = size_sum.saturating_add(em.len());
                    max_mtime = max_mtime.max(to_nanos(&em));
                    if em.is_dir() {
                        if let Ok(sub) = std::fs::read_dir(ent.path()) {
                            for se in sub.flatten() {
                                if let Ok(sm) = se.metadata() {
                                    entry_count += 1;
                                    size_sum = size_sum.saturating_add(sm.len());
                                    max_mtime = max_mtime.max(to_nanos(&sm));
                                }
                            }
                        }
                    }
                }
            }
        }
        Self {
            is_dir: true,
            size_sum,
            entry_count,
            max_mtime_nanos: max_mtime,
        }
    }
}

struct CachedModEntry {
    canonical_path: PathBuf,
    fingerprint: FileFingerprint,
    last_used: u64,
    loaded: LoadedMod,
}

pub struct ActiveEditSession {
    pub id: String,
    pub source_path: PathBuf,
    pub loaded: LoadedMod,
    pub editor: ModEditSession,
}

/// Manages an mtime-validated LRU mod cache AND live stateful in-memory edit sessions.
pub struct McpState {
    cache: Vec<CachedModEntry>,
    pub sessions: HashMap<String, ActiveEditSession>,
    generation: u64,
    tick: u64,
    next_session_seq: u64,
}

impl Default for McpState {
    fn default() -> Self {
        Self::new()
    }
}

impl McpState {
    pub fn new() -> Self {
        Self {
            cache: Vec::new(),
            sessions: HashMap::new(),
            generation: 0,
            tick: 0,
            next_session_seq: 0,
        }
    }

    pub fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    pub fn invalidate_path(&mut self, path: &Path) {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.cache.retain(|e| e.canonical_path != canonical);
    }

    /// Resolve a mod from disk using mtime+size validated LRU cache (never serves stale overwritten files!).
    pub fn get_or_load_path_mut(&mut self, path_str: &str) -> Result<&mut LoadedMod> {
        let path = PathBuf::from(path_str);
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let fp = FileFingerprint::compute(&canonical);
        self.tick += 1;
        let now = self.tick;

        if let Some(pos) = self
            .cache
            .iter()
            .position(|e| e.canonical_path == canonical)
        {
            if self.cache[pos].fingerprint == fp {
                self.cache[pos].last_used = now;
                return Ok(&mut self.cache[pos].loaded);
            }
            // File or directory changed on disk -> reload cleanly!
            self.cache.remove(pos);
        }

        let gen = self.next_generation();
        let loaded = load_mod_from_path(&path, gen)?;
        if self.cache.len() >= MAX_CACHED_MODS {
            if let Some((evict_idx, _)) = self
                .cache
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
            {
                self.cache.remove(evict_idx);
            }
        }
        self.cache.push(CachedModEntry {
            canonical_path: canonical,
            fingerprint: fp,
            last_used: now,
            loaded,
        });
        Ok(&mut self.cache.last_mut().unwrap().loaded)
    }

    /// Resolve a target mod from MCP tool `args`:
    /// accepts either `session_id`, `path: "session:<id>"`, or a normal filesystem `path`.
    pub fn resolve_target_mut(&mut self, args: &Value) -> Result<&mut LoadedMod> {
        let (loaded, _) = self.resolve_target_with_session_mut(args)?;
        Ok(loaded)
    }

    /// Resolve a target mod plus its optional `ModEditSession` (when targeting an open edit session).
    pub fn resolve_target_with_session_mut(
        &mut self,
        args: &Value,
    ) -> Result<(&mut LoadedMod, Option<&ModEditSession>)> {
        if let Some(sid) = extract_session_id(args) {
            let sess = self
                .sessions
                .get_mut(&sid)
                .ok_or_else(|| anyhow!("Edit session {:?} not found", sid))?;
            return Ok((&mut sess.loaded, Some(&sess.editor)));
        }
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Missing required 'path' or 'session_id' argument"))?;
        let loaded = self.get_or_load_path_mut(path)?;
        Ok((loaded, None))
    }

    /// Load an immutable reference to a mod by explicit `(path_opt, session_id_opt)` pair (used by `diff_mods`).
    pub fn load_pair_for_diff(
        &mut self,
        path_a: Option<&str>,
        session_a: Option<&str>,
        path_b: Option<&str>,
        session_b: Option<&str>,
    ) -> Result<(LoadedModRef, LoadedModRef)> {
        let ref_a = self.resolve_diff_ref(path_a, session_a, "A")?;
        let ref_b = self.resolve_diff_ref(path_b, session_b, "B")?;
        Ok((ref_a, ref_b))
    }

    fn resolve_diff_ref(
        &mut self,
        path_opt: Option<&str>,
        sess_opt: Option<&str>,
        label: &str,
    ) -> Result<LoadedModRef> {
        if let Some(sid) = sess_opt.filter(|s| !s.is_empty()) {
            if !self.sessions.contains_key(sid) {
                bail!("Edit session {:?} (side {}) not found", sid, label);
            }
            return Ok(LoadedModRef::Session(sid.to_string()));
        }
        if let Some(p) = path_opt.filter(|s| !s.is_empty()) {
            if let Some(sid) = p.strip_prefix("session:") {
                if !self.sessions.contains_key(sid) {
                    bail!("Edit session {:?} (side {}) not found", sid, label);
                }
                return Ok(LoadedModRef::Session(sid.to_string()));
            }
            let _ = self.get_or_load_path_mut(p)?;
            let canonical = std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
            return Ok(LoadedModRef::Cached(canonical));
        }
        bail!("Missing path or session_id for comparison side {}", label)
    }

    pub fn borrow_ref(&self, r: &LoadedModRef) -> Result<(&LoadedMod, Option<&ModEditSession>)> {
        match r {
            LoadedModRef::Session(sid) => self
                .sessions
                .get(sid)
                .map(|s| (&s.loaded, Some(&s.editor)))
                .ok_or_else(|| anyhow!("Edit session {:?} not found", sid)),
            LoadedModRef::Cached(cp) => self
                .cache
                .iter()
                .find(|e| &e.canonical_path == cp)
                .map(|e| (&e.loaded, None))
                .ok_or_else(|| anyhow!("Cached mod {:?} evicted", cp)),
        }
    }

    pub fn open_session(
        &mut self,
        path_str: &str,
        requested_id: Option<&str>,
    ) -> Result<&mut ActiveEditSession> {
        let path = PathBuf::from(path_str);
        let gen = self.next_generation();
        let loaded = load_mod_from_path(&path, gen)?;
        let sid = if let Some(req) = requested_id.filter(|s| !s.trim().is_empty()) {
            req.trim().to_string()
        } else {
            self.next_session_seq += 1;
            format!("s{}", self.next_session_seq)
        };
        let sess = ActiveEditSession {
            id: sid.clone(),
            source_path: path,
            loaded,
            editor: ModEditSession::default(),
        };
        self.sessions.insert(sid.clone(), sess);
        Ok(self.sessions.get_mut(&sid).unwrap())
    }
}

pub enum LoadedModRef {
    Session(String),
    Cached(PathBuf),
}

pub fn extract_session_id(args: &Value) -> Option<String> {
    if let Some(sid) = args
        .get("session_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return Some(sid.to_string());
    }
    if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
        if let Some(sid) = p.strip_prefix("session:").filter(|s| !s.is_empty()) {
            return Some(sid.to_string());
        }
    }
    None
}
