use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::analysis::{Analysis, Import, Origin, Role, Space, analyze};
use crate::catalog::{read_library_text, summarize_elc};
use crate::formatting::{Indent, extract_indentation_specs};
use crate::intel::{Parsed, definition_usage_and_doc_span, string_value};
use crate::package::{Surroundings, declared_package, user_init_file};
use crate::position::{self, Encoding};
use crate::project::Environment;
use crate::syntax::{Tree, coding_cookie};

const MAX_FILE_BYTES: u64 = 4 << 20;
const MAX_WATCHED_DIRS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexedPosition {
    pub line: u32,
    pub utf8: u32,
    pub utf16: u32,
    pub utf32: u32,
}

impl IndexedPosition {
    pub fn to_lsp(self, encoding: Encoding) -> Value {
        let character = match encoding {
            Encoding::Utf8 => self.utf8,
            Encoding::Utf16 => self.utf16,
            Encoding::Utf32 => self.utf32,
        };
        json!({"line": self.line, "character": character})
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexedRange {
    pub start: IndexedPosition,
    pub end: IndexedPosition,
}

impl IndexedRange {
    pub fn from_ranges(text: &str, ranges: &[(usize, usize)], span: (usize, usize)) -> Self {
        Self {
            start: index_position(text, ranges, span.0),
            end: index_position(text, ranges, span.1),
        }
    }

    pub fn to_lsp(self, encoding: Encoding) -> Value {
        json!({
            "start": self.start.to_lsp(encoding),
            "end": self.end.to_lsp(encoding),
        })
    }
}

fn index_position(text: &str, ranges: &[(usize, usize)], offset: usize) -> IndexedPosition {
    let line = ranges
        .partition_point(|(start, _)| *start <= offset)
        .saturating_sub(1);
    let (start, end) = ranges[line];
    let column = offset.clamp(start, end);
    let prefix = &text[start..column];
    let chars = prefix.chars().count();
    IndexedPosition {
        line: line as u32,
        utf8: position::offset(Encoding::Utf8, prefix, chars) as u32,
        utf16: position::offset(Encoding::Utf16, prefix, chars) as u32,
        utf32: position::offset(Encoding::Utf32, prefix, chars) as u32,
    }
}

pub(crate) fn round_trips(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
        && !bytes.contains(&0)
        && !bytes.starts_with(b"\xef\xbb\xbf")
        && coding_cookie(bytes).is_none_or(|name| name.to_ascii_lowercase().starts_with(b"utf-8"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedDefinition {
    pub name: String,
    pub space: Space,
    pub kind: String,
    pub range: (usize, usize),
    pub full_range: IndexedRange,
    pub selection: (usize, usize),
    pub selection_range: IndexedRange,
    pub origin: Origin,
    pub declaration: bool,
    pub usage: Option<String>,
    pub doc_span: Option<(usize, usize)>,
    pub doc_inline: Option<String>,
}

pub struct FileIndex {
    pub uri: String,
    pub path: PathBuf,
    pub content_hash: [u8; 32],
    pub definitions: Vec<IndexedDefinition>,
    pub(crate) imports: Vec<Import>,
    pub shorthands: Vec<(String, String)>,
    pub(crate) indent_specs: Vec<(String, Indent)>,
    pub round_trips: bool,
    pub dependency: bool,
    /// The package that the file declares with a `Package-Requires` header or
    /// as a `*-pkg.el` descriptor.
    pub(crate) package: Option<String>,
}

impl FileIndex {
    fn read(path: &Path, dependency: bool) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let content_hash: [u8; 32] = Sha256::digest(&bytes).into();
        let exact = round_trips(&bytes);
        let text = String::from_utf8(bytes).ok()?;
        Self::from_source(path, content_hash, &text, false, exact, dependency)
    }

    /// The spans of a compressed source do not address the file, so its index
    /// holds the documentation itself.
    fn from_source(
        path: &Path,
        content_hash: [u8; 32],
        text: &str,
        compressed: bool,
        round_trips: bool,
        dependency: bool,
    ) -> Option<Self> {
        let uri = url::Url::from_file_path(path).ok()?.to_string();
        let tree = Tree::parse_str(text);
        let analysis = analyze(text, &tree);
        let line_ranges: Vec<(usize, usize)> = position::line_ranges(text).collect();
        let mut definitions: Vec<IndexedDefinition> = analysis
            .definitions
            .iter()
            .map(|definition| {
                let (usage, doc_span) = definition_usage_and_doc_span(text, &tree, definition);
                let doc_inline = doc_span
                    .filter(|_| compressed)
                    .map(|(start, end)| string_value(&text[start..end]));
                IndexedDefinition {
                    name: definition.name.clone(),
                    space: definition.space,
                    kind: definition.kind.clone(),
                    range: definition.range,
                    full_range: IndexedRange::from_ranges(text, &line_ranges, definition.range),
                    selection: definition.selection,
                    selection_range: IndexedRange::from_ranges(
                        text,
                        &line_ranges,
                        definition.selection,
                    ),
                    origin: definition.origin.clone(),
                    declaration: definition.declaration,
                    usage,
                    doc_span: doc_span.filter(|_| !compressed),
                    doc_inline,
                }
            })
            .collect();
        definitions.shrink_to_fit();
        let mut imports = analysis.imports;
        imports.shrink_to_fit();
        let mut shorthands = analysis.shorthands;
        shorthands.shrink_to_fit();
        let mut indent_specs = extract_indentation_specs(text, &tree);
        indent_specs.shrink_to_fit();
        Some(Self {
            uri,
            path: path.to_owned(),
            content_hash,
            definitions,
            imports,
            shorthands,
            indent_specs,
            round_trips,
            dependency,
            package: declared_package(path, text),
        })
    }

    fn read_dependency(path: &Path) -> Option<Self> {
        let name = path.file_name().and_then(|n| n.to_str())?;
        if name.ends_with(".el") {
            return Self::read(path, true);
        }
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let content_hash: [u8; 32] = Sha256::digest(&bytes).into();
        if name.ends_with(".el.gz") {
            let text = read_library_text(path)?;
            return Self::from_source(path, content_hash, &text, true, false, true);
        }
        if name.ends_with(".elc") {
            let uri = url::Url::from_file_path(path).ok()?.to_string();
            let (raw_defs, reqs) = summarize_elc(&bytes);
            let mut definitions: Vec<IndexedDefinition> = raw_defs
                .into_iter()
                .map(|definition| IndexedDefinition {
                    name: definition.name,
                    space: definition.space,
                    kind: definition.kind,
                    range: (0, 0),
                    full_range: definition.selection_range,
                    selection: definition.selection,
                    selection_range: definition.selection_range,
                    origin: Origin::Direct,
                    declaration: definition.declaration,
                    usage: definition.usage,
                    doc_span: None,
                    doc_inline: definition.doc,
                })
                .collect();
            definitions.shrink_to_fit();
            let mut imports: Vec<Import> = reqs
                .into_iter()
                .map(|feature| Import {
                    file: feature.clone(),
                    feature: Some(feature),
                })
                .collect();
            imports.shrink_to_fit();
            return Some(Self {
                uri,
                path: path.to_owned(),
                content_hash,
                definitions,
                imports,
                shorthands: Vec::new(),
                indent_specs: Vec::new(),
                round_trips: false,
                dependency: true,
                package: None,
            });
        }
        None
    }

    pub fn provides(&self) -> impl Iterator<Item = &str> {
        self.definitions
            .iter()
            .filter(|definition| definition.space == Space::Feature)
            .map(|definition| definition.name.as_str())
    }

    pub fn provided_feature(&self) -> Option<&str> {
        self.provides().next()
    }

    pub fn load_doc(&self, span: (usize, usize)) -> Option<String> {
        let len = span.1.checked_sub(span.0)?;
        if len > MAX_FILE_BYTES as usize {
            return None;
        }
        let mut file = fs::File::open(&self.path).ok()?;
        file.seek(SeekFrom::Start(span.0 as u64)).ok()?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf).ok()?;
        let literal = String::from_utf8(buf).ok()?;
        Some(string_value(&literal))
    }

    pub fn may_mention(&self, text: &str, name: &str) -> bool {
        text.contains(name)
            || self
                .shorthands
                .iter()
                .any(|(short, long)| name.starts_with(long) && text.contains(short))
    }

    pub(crate) fn parse_full(&self) -> Option<Parsed> {
        let meta = fs::metadata(&self.path).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return None;
        }
        let text = String::from_utf8(fs::read(&self.path).ok()?).ok()?;
        let tree = Tree::parse_str(&text);
        let analysis = analyze(&text, &tree);
        Some(Parsed {
            uri: self.uri.clone(),
            text,
            tree,
            analysis,
        })
    }
}

pub fn requires(analysis: &Analysis) -> impl Iterator<Item = &str> {
    analysis
        .occurrences
        .iter()
        .filter(|occurrence| {
            occurrence.space == Space::Feature && occurrence.role == Role::Reference
        })
        .map(|occurrence| occurrence.name.as_str())
}

#[derive(Default)]
struct Changes {
    paths: HashSet<PathBuf>,
    rewalk: HashSet<PathBuf>,
}

pub struct Workspace {
    pub environments: Vec<Environment>,
    slots: Vec<Option<FileIndex>>,
    free_slots: Vec<u32>,
    files: BTreeMap<PathBuf, u32>,
    by_name: HashMap<String, Vec<u32>>,
    unindexed: HashSet<PathBuf>,
    roots: Vec<PathBuf>,
    dependency_dirs: Vec<PathBuf>,
    watched: HashMap<PathBuf, (u64, u64)>,
    watcher: Option<RecommendedWatcher>,
    changes: Arc<Mutex<Changes>>,
    config_changed: bool,
    touched: bool,
}

fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        // Return freed transient CST/analysis arenas from indexing back to the OS.
        let _ = libc::malloc_trim(0);
    }
}

fn dir_id(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    meta.is_dir().then_some((meta.dev(), meta.ino()))
}

fn dependency_stem_and_rank(path: &Path) -> Option<(&str, u8)> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with(".#") || name == ".dir-locals.el" {
        return None;
    }
    if let Some(stem) = name.strip_suffix(".el") {
        Some((stem, 3))
    } else if let Some(stem) = name.strip_suffix(".el.gz") {
        Some((stem, 2))
    } else if let Some(stem) = name.strip_suffix(".elc") {
        Some((stem, 1))
    } else {
        None
    }
}

/// The best file that still provides the library of a removed dependency file.
fn remaining_sibling(removed: &Path) -> Option<PathBuf> {
    let (stem, _) = dependency_stem_and_rank(removed)?;
    [".el", ".el.gz", ".elc"]
        .into_iter()
        .map(|suffix| removed.with_file_name(format!("{stem}{suffix}")))
        .find(|path| path.is_file())
}

fn is_elisp(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "el")
        && !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".#") || name == ".dir-locals.el")
}

fn source_walk(root: &Path, ignored: Vec<PathBuf>) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .require_git(false)
        .filter_entry(move |entry| !ignored.iter().any(|path| entry.path().starts_with(path)))
        .build()
}

/// Use the indexer's selection rules, but fail the check on incomplete traversal.
pub(crate) fn check_paths(env: &Environment) -> std::io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in source_walk(&env.root, env.ignored.clone()) {
        let entry = entry.map_err(std::io::Error::other)?;
        if let Some(error) = entry.error() {
            return Err(std::io::Error::other(error.to_string()));
        }
        if entry.file_type().is_some_and(|kind| kind.is_file()) && is_elisp(entry.path()) {
            paths.push(entry.into_path());
        }
    }
    paths.sort();
    Ok(paths)
}

impl Workspace {
    pub fn build(environments: Vec<Environment>, watch: bool) -> Self {
        let changes = Arc::new(Mutex::new(Changes::default()));
        let watcher = if watch {
            let sink = Arc::clone(&changes);
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(event) = event
                    && !matches!(event.kind, notify::EventKind::Access(_))
                    && let Ok(mut pending) = sink.lock()
                {
                    if matches!(
                        event.kind,
                        notify::EventKind::Remove(_)
                            | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                    ) {
                        pending.rewalk.extend(event.paths.iter().cloned());
                    }
                    pending.paths.extend(event.paths);
                }
            })
            .ok()
        } else {
            None
        };
        let roots = environments.iter().map(|env| env.root.clone()).collect();
        let mut workspace = Self {
            environments,
            slots: Vec::new(),
            free_slots: Vec::new(),
            files: BTreeMap::new(),
            by_name: HashMap::new(),
            unindexed: HashSet::new(),
            roots,
            dependency_dirs: Vec::new(),
            watched: HashMap::new(),
            watcher,
            changes,
            config_changed: false,
            touched: false,
        };
        for index in 0..workspace.environments.len() {
            let root = workspace.environments[index].root.clone();
            workspace.walk(&root, index);
            let dirs: Vec<PathBuf> = workspace.environments[index]
                .load_paths
                .iter()
                .map(|entry| entry.path.clone())
                .collect();
            for dir in dirs {
                workspace.dependency(&dir);
            }
        }
        workspace.by_name.shrink_to_fit();
        for list in workspace.by_name.values_mut() {
            list.shrink_to_fit();
        }
        trim_allocator();
        workspace
    }

    fn watch(&mut self, dir: &Path) {
        let Some(id) = dir_id(dir) else {
            return;
        };
        if self.watched.get(dir) == Some(&id) {
            return;
        }
        if self.watched.remove(dir).is_some()
            && let Some(watcher) = &mut self.watcher
        {
            let _ = watcher.unwatch(dir);
        }
        if self.watched.len() >= MAX_WATCHED_DIRS {
            return;
        }
        if let Some(watcher) = &mut self.watcher
            && watcher.watch(dir, RecursiveMode::NonRecursive).is_ok()
        {
            self.watched.insert(dir.to_owned(), id);
        }
    }

    fn insert_file(&mut self, path: PathBuf, file: FileIndex) {
        let id = if let Some(&existing) = self.files.get(&path) {
            self.remove_id_from_name_index(existing);
            self.slots[existing as usize] = Some(file);
            existing
        } else if let Some(reused) = self.free_slots.pop() {
            self.slots[reused as usize] = Some(file);
            self.files.insert(path, reused);
            reused
        } else {
            let id = u32::try_from(self.slots.len()).expect("workspace file count fits in u32");
            self.slots.push(Some(file));
            self.files.insert(path, id);
            id
        };
        let file = self.slots[id as usize].as_ref().expect("inserted file");
        let mut names = HashSet::new();
        for definition in &file.definitions {
            if names.insert(definition.name.as_str()) {
                let list = self.by_name.entry(definition.name.clone()).or_default();
                let pos = list.partition_point(|&other| {
                    self.slots[other as usize]
                        .as_ref()
                        .is_some_and(|entry| entry.path < file.path)
                });
                if list.get(pos) != Some(&id) {
                    list.insert(pos, id);
                }
            }
        }
    }

    fn remove_id_from_name_index(&mut self, id: u32) {
        let Some(old) = self.slots.get(id as usize).and_then(Option::as_ref) else {
            return;
        };
        let mut seen = HashSet::new();
        for definition in &old.definitions {
            if !seen.insert(definition.name.as_str()) {
                continue;
            }
            if let Some(list) = self.by_name.get_mut(&definition.name) {
                list.retain(|&entry| entry != id);
                if list.is_empty() {
                    self.by_name.remove(&definition.name);
                }
            }
        }
    }

    fn remove_file(&mut self, path: &Path) -> Option<FileIndex> {
        let id = self.files.remove(path)?;
        self.remove_id_from_name_index(id);
        let removed = self.slots[id as usize].take();
        self.free_slots.push(id);
        removed
    }

    fn drop_subtree(&mut self, prefix: &Path) -> usize {
        let doomed: Vec<PathBuf> = self
            .files
            .keys()
            .filter(|path| path.starts_with(prefix))
            .cloned()
            .collect();
        let removed = doomed.len();
        for path in doomed {
            self.remove_file(&path);
        }
        self.unindexed.retain(|path| !path.starts_with(prefix));
        let stale: Vec<PathBuf> = self
            .watched
            .keys()
            .filter(|path| path.starts_with(prefix))
            .cloned()
            .collect();
        for dir in stale {
            self.watched.remove(&dir);
            if let Some(watcher) = &mut self.watcher {
                let _ = watcher.unwatch(&dir);
            }
        }
        removed
    }

    fn walk(&mut self, root: &Path, env: usize) {
        let ignored = self.environments[env].ignored.clone();
        let walker = source_walk(root, ignored);
        for entry in walker.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Some(kind) if kind.is_dir() => self.watch(path),
                Some(kind) if kind.is_file() && is_elisp(path) => {
                    if let Some(file) = FileIndex::read(path, false) {
                        self.unindexed.remove(path);
                        self.insert_file(path.to_owned(), file);
                    } else {
                        self.unindexed.insert(path.to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    fn inside_roots(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }

    fn dependency(&mut self, dir: &Path) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let external = !self.inside_roots(dir)
            || dir.components().any(|part| {
                part.as_os_str()
                    .to_str()
                    .is_some_and(|name| matches!(name, ".keg" | ".eask" | ".cask"))
            });
        if !external {
            return;
        }
        self.dependency_dirs.push(dir.to_owned());
        self.load_dependency(dir, entries);
    }

    fn load_dependency(&mut self, dir: &Path, entries: fs::ReadDir) {
        self.watch(dir);
        let mut chosen: BTreeMap<String, (u8, PathBuf)> = BTreeMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".#") || name == ".dir-locals.el")
                || !path.is_file()
            {
                continue;
            }
            if let Some((stem, rank)) = dependency_stem_and_rank(&path) {
                match chosen.entry(stem.to_owned()) {
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        slot.insert((rank, path));
                    }
                    std::collections::btree_map::Entry::Occupied(mut slot) => {
                        if rank > slot.get().0 {
                            slot.insert((rank, path));
                        }
                    }
                }
            }
        }
        for (_, (_, path)) in chosen {
            if !self.files.contains_key(&path)
                && let Some(file) = FileIndex::read_dependency(&path)
            {
                self.insert_file(path, file);
            }
        }
    }

    pub fn mark_changed(&self, path: PathBuf) {
        let path = fs::canonicalize(&path).unwrap_or_else(|_| {
            match (
                path.parent()
                    .and_then(|parent| fs::canonicalize(parent).ok()),
                path.file_name(),
            ) {
                (Some(parent), Some(name)) => parent.join(name),
                _ => path.clone(),
            }
        });
        if let Ok(mut pending) = self.changes.lock() {
            pending.rewalk.insert(path.clone());
            pending.paths.insert(path);
        }
    }

    pub fn refresh(&mut self) -> usize {
        let (changed, rewalk): (Vec<PathBuf>, HashSet<PathBuf>) = match self.changes.lock() {
            Ok(mut pending) => (
                pending.paths.drain().collect(),
                std::mem::take(&mut pending.rewalk),
            ),
            Err(_) => return 0,
        };
        self.touched |= !changed.is_empty();
        let mut updated = 0;
        for path in changed {
            let dependency = path
                .parent()
                .is_some_and(|parent| self.dependency_dirs.iter().any(|dir| dir == parent));
            let ignored = self.environments.iter().any(|env| env.is_ignored(&path));
            if ignored || !(dependency || self.inside_roots(&path)) {
                continue;
            }
            if path.is_dir() {
                let needs_rewalk =
                    rewalk.contains(&path) || self.watched.get(&path) != dir_id(&path).as_ref();
                if !dependency
                    && needs_rewalk
                    && let Some((env, _)) = self
                        .environments
                        .iter()
                        .enumerate()
                        .filter(|(_, env)| path.starts_with(&env.root))
                        .max_by_key(|(_, env)| env.root.components().count())
                {
                    self.drop_subtree(&path);
                    if !self.dependency_dirs.iter().any(|dir| path.starts_with(dir)) {
                        self.walk(&path, env);
                    }
                    let nested: Vec<PathBuf> = self
                        .dependency_dirs
                        .iter()
                        .filter(|dir| dir.starts_with(&path))
                        .cloned()
                        .collect();
                    for dir in nested {
                        if let Ok(entries) = fs::read_dir(&dir) {
                            self.load_dependency(&dir, entries);
                        }
                    }
                    updated += 1;
                }
                continue;
            }
            if !dependency
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        matches!(
                            name,
                            "elsmith.toml" | "Keg" | "Eask" | "Cask" | ".dir-locals.el"
                        )
                    })
                && self
                    .roots
                    .iter()
                    .any(|root| path.parent() == Some(root.as_path()))
            {
                self.config_changed = true;
                continue;
            }
            if !path.is_file() {
                updated += self.drop_subtree(&path);
                if dependency
                    && let Some(sibling) = remaining_sibling(&path)
                    && !self.files.contains_key(&sibling)
                    && let Some(file) = FileIndex::read_dependency(&sibling)
                {
                    self.insert_file(sibling, file);
                    updated += 1;
                }
                continue;
            }
            let valid_dep = dependency
                && !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".#") || name == ".dir-locals.el")
                && dependency_stem_and_rank(&path).is_some();
            if !(is_elisp(&path) || valid_dep) {
                continue;
            }
            if dependency
                && let (Some(parent), Some((stem, rank))) =
                    (path.parent(), dependency_stem_and_rank(&path))
            {
                let higher_exists = self.files.keys().any(|other| {
                    other != &path
                        && other.parent() == Some(parent)
                        && dependency_stem_and_rank(other).is_some_and(
                            |(other_stem, other_rank)| other_stem == stem && other_rank > rank,
                        )
                });
                if higher_exists {
                    continue;
                }
                let lower_siblings: Vec<PathBuf> = self
                    .files
                    .keys()
                    .filter(|other| {
                        *other != &path
                            && other.parent() == Some(parent)
                            && dependency_stem_and_rank(other).is_some_and(
                                |(other_stem, other_rank)| other_stem == stem && other_rank < rank,
                            )
                    })
                    .cloned()
                    .collect();
                for lower in lower_siblings {
                    self.remove_file(&lower);
                }
            }
            let read = if dependency {
                FileIndex::read_dependency(&path)
            } else {
                FileIndex::read(&path, false)
            };
            match read {
                Some(file)
                    if self.get_path(&path).is_some_and(|old| {
                        old.content_hash == file.content_hash && old.dependency == file.dependency
                    }) => {}
                Some(file) => {
                    self.unindexed.remove(&path);
                    self.insert_file(path, file);
                    updated += 1;
                }
                None => {
                    if !dependency && path.is_file() {
                        self.unindexed.insert(path.clone());
                    } else {
                        self.unindexed.remove(&path);
                    }
                    updated += usize::from(self.remove_file(&path).is_some());
                }
            }
        }
        updated
    }

    pub(crate) fn take_config_changed(&mut self) -> bool {
        std::mem::take(&mut self.config_changed)
    }

    /// Whether files changed on disk since the last call, even if the index did not.
    pub(crate) fn take_touched(&mut self) -> bool {
        std::mem::take(&mut self.touched)
    }

    pub(crate) fn has_unindexed_sources(&self) -> bool {
        self.unindexed.iter().any(|path| path.exists())
    }

    fn get_path(&self, path: &Path) -> Option<&FileIndex> {
        let &id = self.files.get(path)?;
        self.slots.get(id as usize)?.as_ref()
    }

    pub fn files(&self) -> impl Iterator<Item = &FileIndex> {
        self.files
            .values()
            .filter_map(|&id| self.slots[id as usize].as_ref())
    }

    pub fn files_defining(&self, name: &str) -> impl Iterator<Item = &FileIndex> {
        self.by_name.get(name).into_iter().flat_map(|ids| {
            ids.iter()
                .filter_map(|&id| self.slots[id as usize].as_ref())
        })
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    #[cfg(test)]
    fn watched(&self) -> usize {
        self.watched.len()
    }

    /// What the files on disk around `path` say about its package, or `None`
    /// for a file outside the workspace.
    pub(crate) fn surroundings(&self, path: &Path) -> Option<Surroundings> {
        let real = fs::canonicalize(path);
        let path = real.as_deref().unwrap_or(path);
        let environment = self
            .environments
            .iter()
            .filter(|environment| path.starts_with(&environment.root))
            .max_by_key(|environment| environment.root.components().count())?;
        let mut out = Surroundings {
            manifest: environment.packages.clone(),
            relative: path
                .strip_prefix(&environment.root)
                .ok()
                .map(Path::to_owned),
            ..Surroundings::default()
        };
        let mut nearby = Vec::new();
        for file in self.files() {
            if file.dependency || file.path == path || !file.path.starts_with(&environment.root) {
                continue;
            }
            let (Some(dir), Some(name)) = (
                file.path.parent(),
                file.path.file_name().and_then(|name| name.to_str()),
            ) else {
                continue;
            };
            out.user_config |= user_init_file(name);
            if path.parent() == Some(dir) {
                out.siblings
                    .extend(name.strip_suffix(".el").map(str::to_owned));
            }
            if let Some(package) = &file.package
                && path.starts_with(dir)
            {
                nearby.push((dir.components().count(), package.clone()));
            }
        }
        nearby.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        out.nearby = nearby.into_iter().map(|(_, package)| package).collect();
        Some(out)
    }

    pub fn by_uri(&self, uri: &str) -> Option<&FileIndex> {
        let path = url::Url::parse(uri).ok()?.to_file_path().ok()?;
        self.get_path(&path)
            .or_else(|| self.get_path(&fs::canonicalize(&path).ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::LoadPath;

    #[test]
    fn indexes_roots_and_dependencies_and_respects_ignores() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(root.join("lisp")).unwrap();
        fs::create_dir_all(root.join("build")).unwrap();
        fs::create_dir_all(root.join(".keg/31.1/elpa/dep-1.0")).unwrap();
        fs::write(root.join(".gitignore"), "build/\n.keg/\n").unwrap();
        fs::write(root.join("lisp/a.el"), "(defun a-one () 1)\n(provide 'a)\n").unwrap();
        fs::write(root.join("build/b.el"), "(defun b-one () 1)\n").unwrap();
        fs::write(
            root.join(".keg/31.1/elpa/dep-1.0/dep.el"),
            "(defun dep-one () 1)\n(provide 'dep)\n",
        )
        .unwrap();
        let env = Environment {
            root: root.clone(),
            load_paths: vec![LoadPath {
                path: root.join(".keg/31.1/elpa/dep-1.0"),
                source: "Keg",
            }],
            ..Environment::default()
        };
        let mut workspace = Workspace::build(vec![env], false);
        let mut names: Vec<(String, bool)> = workspace
            .files()
            .map(|file| {
                (
                    file.path.strip_prefix(&root).unwrap().display().to_string(),
                    file.dependency,
                )
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                (".keg/31.1/elpa/dep-1.0/dep.el".to_owned(), true),
                ("lisp/a.el".to_owned(), false),
            ]
        );
        fs::write(root.join("lisp/a.el"), "(defun a-two () 2)\n").unwrap();
        fs::write(root.join("lisp/c.el"), "(defun c-one () 1)\n").unwrap();
        workspace.mark_changed(root.join("lisp/a.el"));
        workspace.mark_changed(root.join("lisp/c.el"));
        assert_eq!(workspace.refresh(), 2);
        let a = workspace
            .by_uri(
                url::Url::from_file_path(root.join("lisp/a.el"))
                    .unwrap()
                    .as_str(),
            )
            .unwrap();
        assert_eq!(a.definitions[0].name, "a-two");
        assert!(
            workspace
                .files_defining("a-two")
                .any(|file| file.path == root.join("lisp/a.el"))
        );
        assert!(workspace.files_defining("a-one").next().is_none());
        assert_eq!(workspace.len(), 3);
        fs::remove_file(root.join("lisp/c.el")).unwrap();
        workspace.mark_changed(root.join("lisp/c.el"));
        workspace.refresh();
        assert_eq!(workspace.len(), 2);
    }

    #[test]
    fn notify_watches_directories_without_recursion() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(root.join("lisp")).unwrap();
        let env = Environment {
            root: root.clone(),
            ..Environment::default()
        };
        let mut workspace = Workspace::build(vec![env], true);
        assert_eq!(workspace.watched(), 2);
        fs::write(root.join("lisp/new.el"), "(defun new-one () 1)\n").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while workspace.is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            workspace.refresh();
        }
        assert_eq!(workspace.len(), 1);
    }

    #[test]
    fn refresh_drops_moved_directories_and_rewalks_recreated_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(root.join("lisp/sub")).unwrap();
        fs::write(root.join("lisp/sub/x.el"), "(defun x-fn () 1)\n").unwrap();
        let env = Environment {
            root: root.clone(),
            ..Environment::default()
        };
        let mut workspace = Workspace::build(vec![env], true);
        assert_eq!(workspace.len(), 1);

        fs::rename(root.join("lisp/sub"), root.join("lisp/sub2")).unwrap();
        workspace.mark_changed(root.join("lisp/sub"));
        workspace.mark_changed(root.join("lisp/sub2"));
        assert!(workspace.refresh() > 0);
        let paths: Vec<String> = workspace
            .files()
            .map(|file| file.path.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(paths, vec!["lisp/sub2/x.el".to_owned()]);

        fs::remove_dir_all(root.join("lisp/sub2")).unwrap();
        workspace.mark_changed(root.join("lisp/sub2"));
        assert!(workspace.refresh() > 0);
        assert!(workspace.is_empty());

        fs::create_dir_all(root.join("lisp/sub2")).unwrap();
        fs::write(root.join("lisp/sub2/y.el"), "(defun y-fn () 1)\n").unwrap();
        workspace.mark_changed(root.join("lisp/sub2"));
        assert!(workspace.refresh() > 0);
        let paths: Vec<String> = workspace
            .files()
            .map(|file| file.path.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(paths, vec!["lisp/sub2/y.el".to_owned()]);

        fs::remove_dir_all(root.join("lisp/sub2")).unwrap();
        fs::create_dir_all(root.join("lisp/sub2")).unwrap();
        fs::write(root.join("lisp/sub2/z.el"), "(defun z-fn () 1)\n").unwrap();
        workspace.mark_changed(root.join("lisp/sub2"));
        assert!(workspace.refresh() > 0);
        let paths: Vec<String> = workspace
            .files()
            .map(|file| file.path.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(paths, vec!["lisp/sub2/z.el".to_owned()]);
    }

    #[test]
    fn refresh_rewalks_marked_directory_recreated_with_same_inode() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let sub = root.join("lisp/sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("x.el"), "(defun x-fn () 1)\n").unwrap();
        let env = Environment {
            root: root.clone(),
            ..Environment::default()
        };
        let mut workspace = Workspace::build(vec![env], true);
        workspace.changes = Arc::new(Mutex::new(Changes::default()));
        assert_eq!(workspace.len(), 1);

        fs::remove_dir_all(&sub).unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("z.el"), "(defun z-fn () 1)\n").unwrap();
        workspace.watched.insert(sub.clone(), dir_id(&sub).unwrap());
        workspace.mark_changed(sub.clone());
        assert_eq!(workspace.refresh(), 1);
        let paths: Vec<String> = workspace
            .files()
            .map(|file| file.path.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(paths, vec!["lisp/sub/z.el".to_owned()]);
    }

    #[test]
    fn refresh_keeps_dependencies_when_marked_directories_rewalk() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let dep = root.join(".keg/31.1/elpa/dep-1.0");
        fs::create_dir_all(root.join("lisp")).unwrap();
        fs::create_dir_all(&dep).unwrap();
        fs::write(root.join(".gitignore"), ".keg/\n").unwrap();
        fs::write(root.join("lisp/a.el"), "(defun a-one () 1)\n").unwrap();
        fs::write(dep.join("dep.el"), "(defun dep-one () 1)\n").unwrap();
        let env = Environment {
            root: root.clone(),
            load_paths: vec![LoadPath {
                path: dep.clone(),
                source: "Keg",
            }],
            ..Environment::default()
        };
        let mut workspace = Workspace::build(vec![env], true);
        workspace.changes = Arc::new(Mutex::new(Changes::default()));
        let indexed = |workspace: &Workspace| {
            let mut names: Vec<(String, bool)> = workspace
                .files()
                .map(|file| {
                    (
                        file.path.strip_prefix(&root).unwrap().display().to_string(),
                        file.dependency,
                    )
                })
                .collect();
            names.sort();
            names
        };
        let expected = vec![
            (".keg/31.1/elpa/dep-1.0/dep.el".to_owned(), true),
            ("lisp/a.el".to_owned(), false),
        ];
        assert_eq!(indexed(&workspace), expected);
        for marked in [root.clone(), dep.clone()] {
            workspace.mark_changed(marked);
            assert_eq!(workspace.refresh(), 1);
            assert_eq!(indexed(&workspace), expected);
            assert_eq!(workspace.watched.get(&dep), dir_id(&dep).as_ref());
        }
    }

    #[test]
    fn compact_index_preserves_multibyte_ranges_docs_and_shorthand_mentions() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let file_path = root.join("demo.el");
        let text = ";;; -*- lexical-binding: t -*-\n\
                    (defun demo-fn (a &optional b)\n  \"Return 😀 value.\"\n  (list a b))\n\
                    ;; Local Variables:\n;; read-symbol-shorthands: ((\"d-\" . \"demo-\"))\n;; End:\n";
        fs::write(&file_path, text).unwrap();
        let env = Environment {
            root: root.clone(),
            ..Environment::default()
        };
        let workspace = Workspace::build(vec![env], false);
        let file = workspace.files_defining("demo-fn").next().unwrap();
        assert_eq!(file.definitions.len(), 1);
        let def = &file.definitions[0];
        assert_eq!(def.usage.as_deref(), Some("(demo-fn A &optional B)"));
        assert_eq!(
            file.load_doc(def.doc_span.unwrap()).as_deref(),
            Some("Return 😀 value.")
        );
        assert_eq!(
            def.selection_range.to_lsp(Encoding::Utf16),
            json!({"start": {"line": 1, "character": 7}, "end": {"line": 1, "character": 14}})
        );
        assert!(file.may_mention("(d-fn 1)", "demo-fn"));
        assert!(!file.may_mention("(other-fn 1)", "demo-fn"));
    }

    #[test]
    fn removing_a_dependency_source_indexes_the_remaining_sibling() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let gzip = |text: &str| {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(text.as_bytes()).unwrap();
            encoder.finish().unwrap()
        };
        let source = "(defun dep-fn () \"Doc.\" 1)\n(provide 'lib)\n";
        let compiled: &[u8] =
            b";ELC\x17\0\0\0\n(defalias 'dep-fn #[0 \"\" [] 0])\n(provide 'lib)\n";
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let (project, dep) = (root.join("project"), root.join("dep"));
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&dep).unwrap();
        fs::write(dep.join("lib.el"), source).unwrap();
        fs::write(dep.join("lib.el.gz"), gzip(source)).unwrap();
        fs::write(dep.join("lib.elc"), compiled).unwrap();
        fs::write(project.join("own.el"), "(defun own-fn () 1)\n").unwrap();
        fs::write(project.join("own.elc"), compiled).unwrap();
        let env = || Environment {
            root: project.clone(),
            load_paths: vec![LoadPath {
                path: dep.clone(),
                source: "elsmith.toml",
            }],
            ..Environment::default()
        };
        let names = |workspace: &Workspace| -> Vec<PathBuf> {
            workspace.files().map(|file| file.path.clone()).collect()
        };
        let mut workspace = Workspace::build(vec![env()], false);
        for (removed, left) in [("lib.el", "lib.el.gz"), ("lib.el.gz", "lib.elc")] {
            fs::remove_file(dep.join(removed)).unwrap();
            workspace.mark_changed(dep.join(removed));
            assert_eq!(workspace.refresh(), 2);
            let file = workspace.files_defining("dep-fn").next().unwrap();
            assert_eq!(file.path, dep.join(left));
            assert!(file.dependency);
            assert_eq!(
                names(&workspace),
                names(&Workspace::build(vec![env()], false))
            );
        }

        // Removing a file that was not indexed leaves the better source alone.
        fs::write(dep.join("lib.el"), source).unwrap();
        workspace.mark_changed(dep.join("lib.el"));
        assert_eq!(workspace.refresh(), 1);
        fs::remove_file(dep.join("lib.elc")).unwrap();
        workspace.mark_changed(dep.join("lib.elc"));
        assert_eq!(workspace.refresh(), 0);
        assert!(workspace.take_touched());
        assert!(!workspace.take_touched());

        // A project file has no compiled fallback.
        fs::remove_file(project.join("own.el")).unwrap();
        workspace.mark_changed(project.join("own.el"));
        assert_eq!(workspace.refresh(), 1);
        assert_eq!(names(&workspace), [dep.join("lib.el")]);
    }

    #[test]
    fn refresh_detects_project_files_and_skips_lower_rank_compiled_dependencies() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let pkg = root.join("proj");
        let dep = root.join("dep");
        fs::create_dir_all(&pkg).unwrap();
        fs::create_dir_all(&dep).unwrap();
        fs::write(dep.join("lib.el"), "(defun dep-fn () 1)\n(provide 'lib)\n").unwrap();
        fs::write(pkg.join("Eask"), "(package \"proj\" \"0.1\" \"d\")\n").unwrap();

        let mut env = crate::project::resolve(
            &pkg,
            &crate::project::Inputs {
                user: &crate::project::UserConfig::default(),
                emacs_version: Some("31.1"),
                trusted: false,
                emacs_load_path: None,
            },
        );
        env.load_paths.push(LoadPath {
            path: dep.clone(),
            source: "elsmith.toml",
        });
        let mut ws = Workspace::build(vec![env], false);
        assert_eq!(ws.files_defining("dep-fn").count(), 1);

        // Adding a lower-rank .elc next to an indexed .el must not duplicate definitions.
        let elc = dep.join("lib.elc");
        fs::write(
            &elc,
            b";ELC\x17\0\0\0\n(defalias 'dep-fn #[0 \"\" [] 0])\n(provide 'lib)\n",
        )
        .unwrap();
        ws.mark_changed(elc);
        assert_eq!(ws.refresh(), 0);
        assert_eq!(ws.files_defining("dep-fn").count(), 1);

        // Lock files and .dir-locals.el inside dependency directories must be ignored.
        fs::write(dep.join(".#lib.el"), "(defun lock-fn () 1)\n").unwrap();
        fs::write(dep.join(".dir-locals.el"), "((nil . ()))\n").unwrap();
        ws.mark_changed(dep.join(".#lib.el"));
        ws.mark_changed(dep.join(".dir-locals.el"));
        assert_eq!(ws.refresh(), 0);
        assert_eq!(ws.files_defining("lock-fn").count(), 0);

        // Updating Eask or .dir-locals.el must mark config_changed.
        ws.mark_changed(pkg.join("Eask"));
        ws.refresh();
        assert!(ws.take_config_changed());

        // Rewalking a directory under a nested workspace root must select the deepest matching root.
        let inner = pkg.join("nested");
        let skip = inner.join("vendor");
        fs::create_dir_all(&skip).unwrap();
        fs::write(inner.join("keep.el"), "(defun inner-keep () 1)\n").unwrap();
        fs::write(skip.join("skip.el"), "(defun inner-skip () 1)\n").unwrap();
        let outer_env = Environment {
            root: pkg.clone(),
            ..Environment::default()
        };
        let inner_env = Environment {
            root: inner.clone(),
            ignored: vec![skip.clone()],
            ..Environment::default()
        };
        let mut nested_ws = Workspace::build(vec![outer_env, inner_env], false);
        nested_ws.mark_changed(inner);
        nested_ws.refresh();
        assert_eq!(nested_ws.files_defining("inner-keep").count(), 1);
        assert_eq!(nested_ws.files_defining("inner-skip").count(), 0);
    }
}
