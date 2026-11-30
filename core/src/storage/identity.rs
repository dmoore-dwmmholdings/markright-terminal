//! Stable identity and file safety (MRK-19, Disegno MRK-R7).
//!
//! Every document and asset gets a stable ID in a portable manifest,
//! `.markright/manifest`. Files keep their readable names and relative
//! paths; the manifest maps ID to path. Path changes (rename, move, delete,
//! restore) are recorded as path events. Content changes only advance the
//! entry's content revision. The two never mix.
//!
//! The manifest is UTF-8 text with `/` paths and LF line ends, the same on
//! every platform. It holds no absolute paths.
//!
//! File safety:
//! - Names are compared by [`name::fold_key`] (NFC, then lower case). Two
//!   names with one key in a folder are reported as a [`Collision`]; both
//!   files keep their own IDs and nothing is renamed or merged.
//! - Reserved Windows device names and other unportable names are not
//!   tracked (see `Scan::skipped`) and cannot be created.
//! - Duplicate or malformed IDs are resolved deterministically: the entry
//!   with the first path (by fold key, then bytes) keeps the ID; every other
//!   entry gets an ID derived from the old ID and its path.
//! - Symbolic links and hidden entries are never tracked, so a sync layer
//!   that uploads manifest entries never uploads them.
//! - The manifest is metadata. If it is lost, `sync_manifest` builds a new
//!   one from the files (new IDs). If it is unreadable, it is kept aside
//!   as `manifest.corrupt-<token>` and a new one is built. Source files are
//!   only read, never written.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::io;

use super::collection::{
    Collection, Committed, MAX_DOCUMENT_BYTES, METADATA_DIR, ScannedFile, Skipped, content_hash,
    unique_token,
};
use super::error::{StorageError, StorageResult};
use super::name;

/// File name of the manifest inside `.markright`.
pub const MANIFEST_FILE: &str = "manifest";
/// Assets larger than this are tracked without a content hash.
pub const MAX_HASHED_ASSET_BYTES: u64 = 64 * 1024 * 1024;
/// Path events and tombstones kept in the manifest (oldest dropped first).
pub const MAX_PATH_EVENTS: usize = 10_000;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const HEADER: &str = "MRKMANIFEST1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntryClass {
    Document,
    Asset,
}

impl EntryClass {
    fn code(self) -> &'static str {
        match self {
            EntryClass::Document => "d",
            EntryClass::Asset => "a",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "d" => Some(EntryClass::Document),
            "a" => Some(EntryClass::Asset),
            _ => None,
        }
    }

    fn of(path: &str) -> Self {
        let file = path.rsplit('/').next().unwrap_or(path);
        if name::document_kind(file).is_some() {
            EntryClass::Document
        } else {
            EntryClass::Asset
        }
    }
}

/// One tracked file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    /// 32 lowercase hex digits. Stable across renames, moves and restores.
    pub id: String,
    pub class: EntryClass,
    /// Collection-relative path with `/` separators, as named on disk.
    pub path: String,
    pub len: u64,
    /// Content hash, or `None` when the file could not be hashed.
    pub hash: Option<u64>,
    /// Content revision. Advances only when the bytes change.
    pub revision: u64,
}

/// A file that is gone. Kept so a restore gets its old ID back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tombstone {
    pub entry: ManifestEntry,
    /// Trash entry holding the file, when it was deleted through the app.
    pub trash_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathEventKind {
    Added,
    Renamed,
    Deleted,
    Restored,
    /// The entry got a new ID because its old one was duplicated or
    /// malformed. `previous_id` holds the old one.
    Reassigned,
}

impl PathEventKind {
    fn code(self) -> &'static str {
        match self {
            PathEventKind::Added => "added",
            PathEventKind::Renamed => "renamed",
            PathEventKind::Deleted => "deleted",
            PathEventKind::Restored => "restored",
            PathEventKind::Reassigned => "reassigned",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "added" => PathEventKind::Added,
            "renamed" => PathEventKind::Renamed,
            "deleted" => PathEventKind::Deleted,
            "restored" => PathEventKind::Restored,
            "reassigned" => PathEventKind::Reassigned,
            _ => return None,
        })
    }
}

/// A path change. Content revisions are never path events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathEvent {
    pub seq: u64,
    pub kind: PathEventKind,
    pub id: String,
    pub previous_id: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// The portable manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    /// Live entries, sorted by path.
    pub entries: Vec<ManifestEntry>,
    /// Gone entries, oldest first.
    pub tombstones: Vec<Tombstone>,
    /// Path events, oldest first.
    pub events: Vec<PathEvent>,
    pub next_seq: u64,
}

impl Manifest {
    pub fn by_path(&self, path: &str) -> Option<&ManifestEntry> {
        self.entries.iter().find(|e| e.path == path)
    }

    pub fn by_id(&self, id: &str) -> Option<&ManifestEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    fn push_event(
        &mut self,
        kind: PathEventKind,
        id: &str,
        previous_id: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
    ) -> PathEvent {
        let ev = PathEvent {
            seq: self.next_seq,
            kind,
            id: id.to_owned(),
            previous_id: previous_id.map(str::to_owned),
            from: from.map(str::to_owned),
            to: to.map(str::to_owned),
        };
        self.next_seq += 1;
        self.events.push(ev.clone());
        ev
    }

    fn trim(&mut self) {
        if self.events.len() > MAX_PATH_EVENTS {
            let drop = self.events.len() - MAX_PATH_EVENTS;
            self.events.drain(..drop);
        }
        if self.tombstones.len() > MAX_PATH_EVENTS {
            let drop = self.tombstones.len() - MAX_PATH_EVENTS;
            self.tombstones.drain(..drop);
        }
    }

    /// Encode as portable manifest text.
    pub fn encode(&self) -> Vec<u8> {
        let hash = |h: Option<u64>| h.map(|h| format!("{h:016x}")).unwrap_or_default();
        let opt = |s: &Option<String>| s.clone().unwrap_or_default();
        let mut t = format!("{HEADER}\nnext\t{}\n", self.next_seq);
        for e in &self.entries {
            t.push_str(&format!(
                "E\t{}\t{}\t{}\t{}\t{}\t{}\n",
                e.class.code(),
                e.id,
                e.revision,
                e.len,
                hash(e.hash),
                e.path
            ));
        }
        for tb in &self.tombstones {
            let e = &tb.entry;
            t.push_str(&format!(
                "T\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                e.class.code(),
                e.id,
                e.revision,
                e.len,
                hash(e.hash),
                opt(&tb.trash_id),
                e.path
            ));
        }
        for v in &self.events {
            t.push_str(&format!(
                "V\t{}\t{}\t{}\t{}\t{}\t{}\n",
                v.seq,
                v.kind.code(),
                v.id,
                opt(&v.previous_id),
                opt(&v.from),
                opt(&v.to)
            ));
        }
        t.into_bytes()
    }

    /// Parse manifest text. Any malformed line makes the whole manifest
    /// unreadable (`None`); it is then kept aside, never half-trusted.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        let next_seq = lines.next()?.strip_prefix("next\t")?.parse().ok()?;
        let mut m = Manifest {
            next_seq,
            ..Manifest::default()
        };
        let field = |s: &str| (!s.contains('\t') && !s.is_empty()).then(|| s.to_owned());
        let path = |s: &str| {
            name::components(s)
                .ok()
                .filter(|p| !p.is_empty())
                .map(|_| s.to_owned())
        };
        let hash = |s: &str| -> Option<Option<u64>> {
            if s.is_empty() {
                Some(None)
            } else {
                u64::from_str_radix(s, 16).ok().map(Some)
            }
        };
        let opt = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        for line in lines {
            let f: Vec<&str> = line.split('\t').collect();
            match f.first().copied()? {
                "E" if f.len() == 7 => m.entries.push(ManifestEntry {
                    class: EntryClass::parse(f[1])?,
                    id: field(f[2])?,
                    revision: f[3].parse().ok()?,
                    len: f[4].parse().ok()?,
                    hash: hash(f[5])?,
                    path: path(f[6])?,
                }),
                "T" if f.len() == 8 => m.tombstones.push(Tombstone {
                    entry: ManifestEntry {
                        class: EntryClass::parse(f[1])?,
                        id: field(f[2])?,
                        revision: f[3].parse().ok()?,
                        len: f[4].parse().ok()?,
                        hash: hash(f[5])?,
                        path: path(f[7])?,
                    },
                    trash_id: opt(f[6]),
                }),
                "V" if f.len() == 7 => {
                    let seq: u64 = f[1].parse().ok()?;
                    if seq >= m.next_seq {
                        return None;
                    }
                    m.events.push(PathEvent {
                        seq,
                        kind: PathEventKind::parse(f[2])?,
                        id: field(f[3])?,
                        previous_id: opt(f[4]),
                        from: opt(f[5]),
                        to: opt(f[6]),
                    });
                }
                _ => return None,
            }
        }
        Some(m)
    }
}

/// Names in one folder that a case- or normalization-insensitive volume
/// would treat as one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    /// The shared [`name::fold_key`] of the full path.
    pub key: String,
    /// The colliding paths, sorted by bytes.
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestSource {
    /// An existing manifest was read.
    Loaded,
    /// No manifest: a new one was built from the files.
    Missing,
    /// The manifest was unreadable. It was kept at `preserved_as` (relative
    /// to the collection root) and a new one was built.
    Corrupt { preserved_as: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestReport {
    pub manifest: Manifest,
    pub source: ManifestSource,
    /// Path events added by this sync.
    pub new_events: Vec<PathEvent>,
    /// IDs whose content revision advanced in this sync.
    pub revised: Vec<String>,
    pub collisions: Vec<Collision>,
    /// Entries that are not tracked: hidden, symbolic links, unportable
    /// names (including reserved Windows device names), special files.
    pub not_tracked: Vec<Skipped>,
}

/// A new random 128-bit ID as 32 lowercase hex digits.
pub fn new_id() -> String {
    let token = unique_token();
    let mut out = String::with_capacity(32);
    for salt in 0..2u8 {
        let mut h = RandomState::new().build_hasher();
        h.write(token.as_bytes());
        h.write_u8(salt);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// The ID a duplicate or malformed ID is replaced with: a function of the
/// old ID and the path only, so every device resolves it the same way.
pub fn derived_id(old: &str, path: &str) -> String {
    let a = content_hash(format!("mrk-id-a\0{old}\0{path}").as_bytes());
    let b = content_hash(format!("mrk-id-b\0{old}\0{path}").as_bytes());
    format!("{a:016x}{b:016x}")
}

/// Whether `id` has the manifest's ID form.
pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Group paths whose fold keys are equal. Deterministic: groups sorted by
/// key, paths sorted by bytes.
pub fn find_collisions<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<Collision> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in paths {
        groups
            .entry(name::fold_key(p))
            .or_default()
            .push(p.to_owned());
    }
    groups
        .into_iter()
        .filter_map(|(key, mut paths)| {
            paths.sort();
            paths.dedup();
            (paths.len() > 1).then_some(Collision { key, paths })
        })
        .collect()
}

/// Order used to pick which entry keeps a shared ID.
fn path_order(a: &str, b: &str) -> std::cmp::Ordering {
    name::fold_key(a)
        .cmp(&name::fold_key(b))
        .then_with(|| a.cmp(b))
}

/// Give every live entry a unique, well-formed ID. Returns the events.
fn resolve_ids(m: &mut Manifest) -> Vec<PathEvent> {
    let mut events = Vec::new();
    let mut order: Vec<usize> = (0..m.entries.len()).collect();
    order.sort_by(|&a, &b| path_order(&m.entries[a].path, &m.entries[b].path));
    let mut seen: HashSet<String> = HashSet::new();
    for i in order {
        let old = m.entries[i].id.clone();
        if valid_id(&old) && seen.insert(old.clone()) {
            continue;
        }
        let path = m.entries[i].path.clone();
        let mut id = derived_id(&old, &path);
        let mut n = 0u32;
        while seen.contains(&id) {
            n += 1;
            id = derived_id(&format!("{old}#{n}"), &path);
        }
        seen.insert(id.clone());
        m.entries[i].id = id.clone();
        events.push(m.push_event(
            PathEventKind::Reassigned,
            &id,
            Some(&old),
            Some(&path),
            Some(&path),
        ));
    }
    // A tombstone never shares an ID with a live entry.
    m.tombstones.retain(|t| !seen.contains(&t.entry.id));
    events
}

struct Current {
    class: EntryClass,
    path: String,
    len: u64,
    hash: Option<u64>,
}

/// Index of the single item in `items` with `key`, if exactly one.
fn unique_by<T, K: std::hash::Hash + Eq>(
    items: impl Iterator<Item = (usize, T)>,
    key: impl Fn(&T) -> Option<K>,
) -> HashMap<K, Option<usize>> {
    let mut map: HashMap<K, Option<usize>> = HashMap::new();
    for (i, item) in items {
        if let Some(k) = key(&item) {
            map.entry(k)
                .and_modify(|slot| *slot = None)
                .or_insert(Some(i));
        }
    }
    map
}

impl Collection {
    fn manifest_rel() -> String {
        format!("{METADATA_DIR}/{MANIFEST_FILE}")
    }

    /// Read the manifest. `Ok(None)` when there is none.
    fn read_manifest_bytes(&self) -> io::Result<Option<Vec<u8>>> {
        let path = self.root().join(METADATA_DIR).join(MANIFEST_FILE);
        match self.fs().read(&path, MAX_MANIFEST_BYTES) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The manifest as stored, or `None` if it is missing or unreadable.
    pub fn load_manifest(&self) -> Option<Manifest> {
        Manifest::decode(&self.read_manifest_bytes().ok()??)
    }

    fn write_manifest(&self, op: &'static str, m: &Manifest) -> StorageResult<bool> {
        let dir = self.metadata_dir(op, "")?;
        let target = dir.join(MANIFEST_FILE);
        let bytes = m.encode();
        if self.fs().entry(&target).is_ok() {
            self.publish_replace(op, MANIFEST_FILE, &dir, &target, &bytes)
        } else {
            self.publish_new(op, MANIFEST_FILE, &dir, MANIFEST_FILE, |tmp| {
                self.fs().write_new(tmp, &bytes)
            })
        }
    }

    fn fingerprint(&self, class: EntryClass, f: &ScannedFile) -> Option<u64> {
        let limit = match class {
            EntryClass::Document => MAX_DOCUMENT_BYTES,
            EntryClass::Asset => MAX_HASHED_ASSET_BYTES,
        };
        if f.len > limit {
            return None;
        }
        let abs = f
            .path
            .split('/')
            .fold(self.root().to_path_buf(), |p, part| p.join(part));
        self.fs().read(&abs, limit).ok().map(|b| content_hash(&b))
    }

    /// Bring the manifest in line with the files on disk and write it.
    ///
    /// Matching, in order: same path; same path after Unicode NFC; same
    /// class, length and content hash (unique on both sides). A file that
    /// matches no entry gets back the ID of a unique matching tombstone
    /// (restored) or a new ID (added). An entry that matches no file
    /// becomes a tombstone (deleted). Source files are only read.
    pub fn sync_manifest(&self) -> StorageResult<Committed<ManifestReport>> {
        let op = "sync manifest";
        let stored = self
            .read_manifest_bytes()
            .map_err(|e| StorageError::from_io(op, Self::manifest_rel(), &e))?;
        let (mut m, source) = match &stored {
            None => (Manifest::default(), ManifestSource::Missing),
            Some(bytes) => match Manifest::decode(bytes) {
                Some(m) => (m, ManifestSource::Loaded),
                None => {
                    let preserved = self.preserve_corrupt(op)?;
                    (
                        Manifest::default(),
                        ManifestSource::Corrupt {
                            preserved_as: preserved,
                        },
                    )
                }
            },
        };
        let mut new_events = resolve_ids(&mut m);

        let scan = self.scan()?;
        let mut current: Vec<Current> = Vec::new();
        for (class, list) in [
            (EntryClass::Document, &scan.documents),
            (EntryClass::Asset, &scan.assets),
        ] {
            for f in list {
                current.push(Current {
                    class,
                    path: f.path.clone(),
                    len: f.len,
                    hash: self.fingerprint(class, f),
                });
            }
        }
        current.sort_by(|a, b| a.path.cmp(&b.path));

        let mut old: Vec<Option<ManifestEntry>> = std::mem::take(&mut m.entries)
            .into_iter()
            .map(Some)
            .collect();
        let mut owner: Vec<Option<ManifestEntry>> = vec![None; current.len()];

        // 1. Same path (first entry wins if the manifest repeats a path).
        let mut by_path: HashMap<String, usize> = HashMap::new();
        for (i, e) in old.iter().enumerate() {
            if let Some(e) = e {
                by_path.entry(e.path.clone()).or_insert(i);
            }
        }
        for (ci, c) in current.iter().enumerate() {
            if let Some(&oi) = by_path.get(&c.path) {
                owner[ci] = old[oi].take();
            }
        }
        // 2. Same path after NFC (a name re-encoded by another platform).
        // 3. Same content (renamed or moved outside the app).
        type Key = (EntryClass, String, u64, u64);
        type MatchKey = fn(EntryClass, &str, u64, Option<u64>) -> Option<Key>;
        let passes: [MatchKey; 2] = [
            |class, path, _, _| Some((class, name::nfc(path), 0, 0)),
            |class, _, len, hash| hash.map(|h| (class, String::new(), len, h)),
        ];
        for key in passes {
            let olds = unique_by(
                old.iter()
                    .enumerate()
                    .filter_map(|(i, e)| e.as_ref().map(|e| (i, e))),
                |e| key(e.class, &e.path, e.len, e.hash),
            );
            let curs = unique_by(
                current
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| owner[*i].is_none()),
                |c| key(c.class, &c.path, c.len, c.hash),
            );
            for (k, ci) in curs {
                if let (Some(ci), Some(Some(oi))) = (ci, olds.get(&k)) {
                    owner[ci] = old[*oi].take();
                }
            }
        }

        // 4. Entries with no file are gone.
        let mut gone: Vec<ManifestEntry> = old.into_iter().flatten().collect();
        gone.sort_by(|a, b| a.path.cmp(&b.path));
        for e in gone {
            new_events.push(m.push_event(PathEventKind::Deleted, &e.id, None, Some(&e.path), None));
            m.tombstones.push(Tombstone {
                entry: e,
                trash_id: None,
            });
        }

        // 5. Files with no entry: restored from a tombstone, or added.
        let tomb_key =
            |class: EntryClass, len: u64, hash: Option<u64>| hash.map(|h| (class, len, h));
        let tombs = unique_by(m.tombstones.iter().enumerate(), |t| {
            tomb_key(t.entry.class, t.entry.len, t.entry.hash)
        });
        let unowned = unique_by(
            current
                .iter()
                .enumerate()
                .filter(|(i, _)| owner[*i].is_none()),
            |c| tomb_key(c.class, c.len, c.hash),
        );
        let mut revived: Vec<(usize, usize)> = unowned
            .into_iter()
            .filter_map(|(k, ci)| Some((ci?, tombs.get(&k).copied().flatten()?)))
            .collect();
        revived.sort();
        let mut taken_tombs: Vec<usize> = Vec::new();
        for (ci, ti) in revived {
            let mut e = m.tombstones[ti].entry.clone();
            new_events.push(m.push_event(
                PathEventKind::Restored,
                &e.id,
                None,
                Some(&e.path),
                Some(&current[ci].path),
            ));
            e.path = current[ci].path.clone();
            owner[ci] = Some(e);
            taken_tombs.push(ti);
        }
        let mut ti = 0;
        m.tombstones.retain(|_| {
            ti += 1;
            !taken_tombs.contains(&(ti - 1))
        });

        let mut revised = Vec::new();
        let mut used_ids: HashSet<String> = owner.iter().flatten().map(|e| e.id.clone()).collect();
        for (ci, c) in current.iter().enumerate() {
            let entry = match owner[ci].take() {
                Some(mut e) => {
                    if e.path != c.path {
                        new_events.push(m.push_event(
                            PathEventKind::Renamed,
                            &e.id,
                            None,
                            Some(&e.path),
                            Some(&c.path),
                        ));
                        e.path = c.path.clone();
                    }
                    e.class = c.class;
                    // Content revision: advances only on a known change.
                    if c.hash.is_some() && (c.hash != e.hash || c.len != e.len) {
                        if e.hash.is_some() {
                            e.revision += 1;
                            revised.push(e.id.clone());
                        }
                        e.hash = c.hash;
                        e.len = c.len;
                    }
                    e
                }
                None => {
                    let mut id = new_id();
                    while used_ids.contains(&id) {
                        id = new_id();
                    }
                    used_ids.insert(id.clone());
                    new_events.push(m.push_event(
                        PathEventKind::Added,
                        &id,
                        None,
                        None,
                        Some(&c.path),
                    ));
                    ManifestEntry {
                        id,
                        class: c.class,
                        path: c.path.clone(),
                        len: c.len,
                        hash: c.hash,
                        revision: 1,
                    }
                }
            };
            m.entries.push(entry);
        }
        // Tombstones never share an ID with a live entry.
        m.tombstones.retain(|t| !used_ids.contains(&t.entry.id));
        m.trim();

        let collisions = find_collisions(
            current
                .iter()
                .map(|c| c.path.as_str())
                .chain(scan.folders.iter().map(String::as_str)),
        );
        let encoded = m.encode();
        let durable = if stored.as_deref() == Some(encoded.as_slice()) {
            true
        } else {
            self.write_manifest(op, &m)?
        };
        Ok(Committed {
            value: ManifestReport {
                manifest: m,
                source,
                new_events,
                revised,
                collisions,
                not_tracked: scan.skipped,
            },
            durable,
        })
    }

    /// Move an unreadable manifest aside. Returns its new relative path.
    fn preserve_corrupt(&self, op: &'static str) -> StorageResult<String> {
        let dir = self.root().join(METADATA_DIR);
        let name = format!("{MANIFEST_FILE}.corrupt-{}", unique_token());
        self.fs()
            .rename(&dir.join(MANIFEST_FILE), &dir.join(&name))
            .map_err(|e| StorageError::from_io(op, Self::manifest_rel(), &e))?;
        let _ = self.fs().sync_dir(&dir);
        Ok(format!("{METADATA_DIR}/{name}"))
    }

    /// Apply an app-made path change to an existing manifest. Best effort:
    /// no manifest, an unreadable one or a failed write changes nothing,
    /// and the next `sync_manifest` reconciles from the files.
    fn note(&self, change: impl FnOnce(&mut Manifest) -> bool) {
        let Ok(Some(bytes)) = self.read_manifest_bytes() else {
            return;
        };
        let Some(mut m) = Manifest::decode(&bytes) else {
            return;
        };
        if change(&mut m) {
            m.trim();
            let _ = self.write_manifest("update manifest", &m);
        }
    }

    pub(super) fn note_moved(&self, from: &str, to: &str) {
        self.note(|m| {
            let Some(i) = m.entries.iter().position(|e| e.path == from) else {
                return false;
            };
            m.entries[i].path = to.to_owned();
            m.entries[i].class = EntryClass::of(to);
            let id = m.entries[i].id.clone();
            m.push_event(PathEventKind::Renamed, &id, None, Some(from), Some(to));
            m.entries.sort_by(|a, b| a.path.cmp(&b.path));
            true
        });
    }

    pub(super) fn note_deleted(&self, path: &str, trash_id: &str) {
        self.note(|m| {
            let Some(i) = m.entries.iter().position(|e| e.path == path) else {
                return false;
            };
            let e = m.entries.remove(i);
            let id = e.id.clone();
            m.push_event(PathEventKind::Deleted, &id, None, Some(path), None);
            m.tombstones.push(Tombstone {
                entry: e,
                trash_id: Some(trash_id.to_owned()),
            });
            true
        });
    }

    pub(super) fn note_restored(&self, trash_id: &str, to: &str) {
        self.note(|m| {
            let Some(i) = m
                .tombstones
                .iter()
                .position(|t| t.trash_id.as_deref() == Some(trash_id))
            else {
                return false;
            };
            if m.entries.iter().any(|e| e.path == to) {
                return false;
            }
            let mut e = m.tombstones.remove(i).entry;
            let from = std::mem::replace(&mut e.path, to.to_owned());
            e.class = EntryClass::of(to);
            let id = e.id.clone();
            m.push_event(PathEventKind::Restored, &id, None, Some(&from), Some(to));
            m.entries.push(e);
            m.entries.sort_by(|a, b| a.path.cmp(&b.path));
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_round_trips() {
        let mut m = Manifest::default();
        m.entries.push(ManifestEntry {
            id: "0".repeat(32),
            class: EntryClass::Document,
            path: "a/Caf\u{e9}.md".into(),
            len: 3,
            hash: Some(7),
            revision: 2,
        });
        m.tombstones.push(Tombstone {
            entry: ManifestEntry {
                id: "1".repeat(32),
                class: EntryClass::Asset,
                path: "assets/x.png".into(),
                len: 9,
                hash: None,
                revision: 1,
            },
            trash_id: Some("ab-cd".into()),
        });
        m.push_event(
            PathEventKind::Deleted,
            &"1".repeat(32),
            None,
            Some("assets/x.png"),
            None,
        );
        assert_eq!(Manifest::decode(&m.encode()), Some(m));
    }

    #[test]
    fn malformed_manifest_is_refused_whole() {
        assert!(Manifest::decode(b"MRKMANIFEST1\nnext\t0\nE\tx\n").is_none());
        assert!(Manifest::decode(b"MRKMANIFEST1\nnext\t0\nE\td\tid\t1\t1\t\t../up.md\n").is_none());
        assert!(Manifest::decode(b"other\n").is_none());
    }

    #[test]
    fn derived_ids_are_deterministic_and_valid() {
        let a = derived_id("dup", "a.md");
        assert_eq!(a, derived_id("dup", "a.md"));
        assert_ne!(a, derived_id("dup", "b.md"));
        assert!(valid_id(&a));
        assert!(valid_id(&new_id()));
        assert_ne!(new_id(), new_id());
    }
}
