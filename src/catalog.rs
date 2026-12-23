use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::analysis::{Form, Space, analyze, forms};
use crate::intel::{definition_usage_and_doc_span, string_value};
use crate::position;
use crate::syntax::{Kind as Syntax, Tree};
use crate::workspace::{IndexedPosition, IndexedRange};

pub const SCHEMA: u32 = 2;
const EXTRACTOR: &str = include_str!("catalog/extract.el");
const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LIBRARY_BYTES: usize = 8 << 20;
const MAX_REQUIRED_LIBRARIES: usize = 32;
const MAX_SUB_LIBRARIES: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Function {
    pub name: String,
    pub kind: String,
    pub usage: Option<String>,
    pub doc: Option<String>,
    pub file: Option<String>,
    pub autoload: bool,
    pub alias: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Variable {
    pub name: String,
    pub special: bool,
    pub constant: bool,
    pub doc: Option<String>,
    pub file: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Extracted {
    pub schema: u32,
    pub version: String,
    pub lisp_directory: String,
    pub data_directory: String,
    pub source_directory: Option<String>,
    pub load_path: Vec<String>,
    pub features: Vec<String>,
    pub loaded_during_extraction: Vec<String>,
    pub functions: Vec<Function>,
    pub variables: Vec<Variable>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    schema: u32,
    emacs: PathBuf,
    mtime: i64,
    mtime_nsec: i64,
    size: u64,
    stdlib: String,
    catalog: Extracted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Function,
    Subr,
    Macro,
    SpecialForm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Lisp(PathBuf),
    C { file: String, path: Option<PathBuf> },
    Unknown,
}

#[derive(Clone, Debug)]
pub struct LibraryDefinition {
    pub name: String,
    pub space: Space,
    pub kind: String,
    pub declaration: bool,
    pub selection: (usize, usize),
    pub selection_range: IndexedRange,
    pub usage: Option<String>,
    pub doc: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LibrarySummary {
    pub path: PathBuf,
    pub source_path: Option<PathBuf>,
    pub definitions: Vec<LibraryDefinition>,
    pub requires: Vec<String>,
    /// Libraries that loading this one also loads with `load`.
    pub loads: Vec<String>,
}

pub struct Catalog {
    pub emacs: PathBuf,
    pub key: String,
    pub cache_file: PathBuf,
    pub data: Extracted,
    functions: HashMap<String, usize>,
    variables: HashMap<String, usize>,
    libraries: HashMap<String, PathBuf>,
    preloaded: HashSet<String>,
    library_cache: Mutex<HashMap<PathBuf, Option<Arc<LibrarySummary>>>>,
}

#[derive(Debug)]
pub struct Built {
    pub catalog: Catalog,
    pub cached: bool,
    pub duration: Duration,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("emacs", &self.emacs)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn cache_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".cache"))
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No cache directory"))?;
    Ok(base.join("elsmith"))
}

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

pub fn locate_emacs(
    explicit: Option<&Path>,
    configured: Option<&Path>,
    excluded_roots: &[PathBuf],
) -> io::Result<PathBuf> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    for (origin, path) in [("--emacs", explicit), ("emacs_path", configured)] {
        if let Some(path) = path {
            if !path.is_absolute() {
                return Err(invalid(format!(
                    "{origin} must be an absolute path: {}",
                    path.display()
                )));
            }
            if !executable(path) {
                return Err(invalid(format!(
                    "{origin} is not an executable file: {}",
                    path.display()
                )));
            }
            return fs::canonicalize(path);
        }
    }
    let search = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&search) {
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join("emacs");
        if !executable(&candidate) {
            continue;
        }
        let Ok(real) = fs::canonicalize(&candidate) else {
            continue;
        };
        let inside = |root: &PathBuf| {
            fs::canonicalize(root)
                .is_ok_and(|root| real.starts_with(&root) || dir.starts_with(&root))
        };
        if excluded_roots.iter().any(inside) {
            continue;
        }
        return Ok(real);
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Emacs was not found in the user configuration or the system PATH",
    ))
}

fn emacs_key(emacs: &Path) -> io::Result<(String, fs::Metadata)> {
    let meta = fs::metadata(emacs)?;
    let mut hasher = Sha256::new();
    hasher.update(SCHEMA.to_le_bytes());
    hasher.update(emacs.as_os_str().as_encoded_bytes());
    hasher.update([0]);
    hasher.update(meta.mtime().to_le_bytes());
    hasher.update(meta.mtime_nsec().to_le_bytes());
    hasher.update(meta.size().to_le_bytes());
    Ok((hex(&hasher.finalize()[..8]), meta))
}

fn stdlib_fingerprint(load_path: &[String]) -> String {
    let mut hasher = Sha256::new();
    for dir in load_path {
        hasher.update(dir.as_bytes());
        hasher.update([0]);
        if let Ok(meta) = fs::metadata(dir) {
            hasher.update(meta.mtime().to_le_bytes());
            hasher.update(meta.mtime_nsec().to_le_bytes());
            hasher.update(meta.ino().to_le_bytes());
        }
        hasher.update([1]);
    }
    hex(&hasher.finalize()[..16])
}

pub fn extract(emacs: &Path) -> io::Result<Extracted> {
    use std::os::unix::process::CommandExt;

    const MAX_EXTRACT_STDERR_BYTES: u64 = 64 * 1024;
    const MAX_CATALOG_JSON_BYTES: u64 = 64 * 1024 * 1024;

    let work = tempfile::tempdir()?;
    let scripts = tempfile::tempdir()?;
    let script = scripts.path().join("extract.el");
    fs::write(&script, EXTRACTOR)?;
    let mut command = Command::new(emacs);
    command
        .arg("-Q")
        .arg("--batch")
        .arg("-l")
        .arg(&script)
        .current_dir(work.path())
        .env_clear()
        .env("HOME", work.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0);
    #[cfg(target_os = "linux")]
    {
        let parent = unsafe { libc::getpid() };
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn()?;
    let group = child.id() as libc::pid_t;
    let stderr = child.stderr.take().expect("stderr is piped");
    let reader = std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = stderr.take(MAX_EXTRACT_STDERR_BYTES).read_to_end(&mut raw);
        String::from_utf8_lossy(&raw).into_owned()
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > TIMEOUT {
            unsafe { libc::kill(-group, libc::SIGKILL) };
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Emacs did not finish the catalog extraction",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let errors = reader.join().unwrap_or_default();
    if !status.success() {
        let tail: String = errors.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
        return Err(io::Error::other(format!(
            "Emacs exited with {status} during the catalog extraction: {tail}"
        )));
    }
    let json_path = work.path().join("catalog.json");
    let meta = fs::metadata(&json_path)?;
    if meta.len() > MAX_CATALOG_JSON_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The catalog output exceeds the maximum allowed size",
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(&json_path)?
        .take(MAX_CATALOG_JSON_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CATALOG_JSON_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The catalog output exceeds the maximum allowed size",
        ));
    }
    let text = String::from_utf8_lossy(&bytes);
    let data: Extracted = serde_json::from_str(&text)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if data.schema != SCHEMA {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The catalog extractor reported another schema",
        ));
    }
    Ok(data)
}

fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().expect("cache files have a parent");
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    io::Write::write_all(&mut temp, bytes)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

impl Catalog {
    pub fn from_data(emacs: PathBuf, key: String, cache_file: PathBuf, data: Extracted) -> Self {
        let functions = data
            .functions
            .iter()
            .enumerate()
            .map(|(index, function)| (function.name.clone(), index))
            .collect();
        let variables = data
            .variables
            .iter()
            .enumerate()
            .map(|(index, variable)| (variable.name.clone(), index))
            .collect();
        let mut libraries: HashMap<String, PathBuf> = HashMap::new();
        let rank_of = |path: &Path| -> u8 {
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                return 0;
            };
            if name.ends_with(".el") {
                3
            } else if name.ends_with(".el.gz") {
                2
            } else if name.ends_with(".elc") {
                1
            } else {
                0
            }
        };
        for dir in &data.load_path {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            let mut names: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .collect();
            names.sort();
            for path in names {
                let Some(file) = path.file_name().and_then(OsStr::to_str) else {
                    continue;
                };
                if file.starts_with(".#") || file == ".dir-locals.el" || !path.is_file() {
                    continue;
                }
                let stem = file
                    .strip_suffix(".el.gz")
                    .or_else(|| file.strip_suffix(".el"))
                    .or_else(|| file.strip_suffix(".elc"));
                if let Some(stem) = stem {
                    let rank = rank_of(&path);
                    match libraries.entry(stem.to_owned()) {
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            slot.insert(path);
                        }
                        std::collections::hash_map::Entry::Occupied(mut slot) => {
                            if rank > rank_of(slot.get()) && slot.get().parent() == path.parent() {
                                slot.insert(path);
                            }
                        }
                    }
                }
            }
        }
        let preloaded: HashSet<String> = data.features.iter().cloned().collect();
        Self {
            emacs,
            key,
            cache_file,
            data,
            functions,
            variables,
            libraries,
            preloaded,
            library_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn load_or_build(emacs: &Path, cache: &Path, force: bool) -> io::Result<Built> {
        let started = Instant::now();
        let (key, meta) = emacs_key(emacs)?;
        let cache_file = cache.join("catalog").join(format!("{key}.json"));
        if !force && let Some(catalog) = Self::load(emacs, &key, &cache_file, &meta) {
            return Ok(Built {
                catalog,
                cached: true,
                duration: started.elapsed(),
            });
        }
        let data = extract(emacs)?;
        let stored = Stored {
            schema: SCHEMA,
            emacs: emacs.to_owned(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            size: meta.size(),
            stdlib: stdlib_fingerprint(&data.load_path),
            catalog: data,
        };
        let bytes = serde_json::to_vec(&stored)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        write_atomic(&cache_file, &bytes, 0o644)?;
        Ok(Built {
            catalog: Self::from_data(emacs.to_owned(), key, cache_file, stored.catalog),
            cached: false,
            duration: started.elapsed(),
        })
    }

    fn load(emacs: &Path, key: &str, cache_file: &Path, meta: &fs::Metadata) -> Option<Self> {
        let bytes = fs::read(cache_file).ok()?;
        let stored: Stored = serde_json::from_slice(&bytes).ok()?;
        let valid = stored.schema == SCHEMA
            && stored.emacs == emacs
            && stored.mtime == meta.mtime()
            && stored.mtime_nsec == meta.mtime_nsec()
            && stored.size == meta.size()
            && stored.stdlib == stdlib_fingerprint(&stored.catalog.load_path);
        valid.then(|| {
            Self::from_data(
                emacs.to_owned(),
                key.to_owned(),
                cache_file.to_owned(),
                stored.catalog,
            )
        })
    }

    pub fn cached(emacs: &Path, cache: &Path) -> io::Result<Option<Self>> {
        let (key, meta) = emacs_key(emacs)?;
        let cache_file = cache.join("catalog").join(format!("{key}.json"));
        Ok(Self::load(emacs, &key, &cache_file, &meta))
    }

    pub fn function(&self, name: &str) -> Option<&Function> {
        self.functions
            .get(name)
            .map(|index| &self.data.functions[*index])
    }

    pub fn variable(&self, name: &str) -> Option<&Variable> {
        self.variables
            .get(name)
            .map(|index| &self.data.variables[*index])
    }

    pub fn kind(&self, name: &str) -> Option<Kind> {
        let function = self.function(name)?;
        Some(match function.kind.as_str() {
            "special-form" => Kind::SpecialForm,
            "macro" => Kind::Macro,
            "subr" => Kind::Subr,
            _ => Kind::Function,
        })
    }

    pub fn libraries(&self) -> impl Iterator<Item = &str> {
        self.libraries.keys().map(String::as_str)
    }

    pub fn library(&self, name: &str) -> Option<&Path> {
        self.libraries.get(name).map(PathBuf::as_path)
    }

    pub fn library_summary_at(&self, path: &Path) -> Option<Arc<LibrarySummary>> {
        if let Some(cached) = self.library_cache.lock().ok()?.get(path) {
            return cached.clone();
        }
        let summary = read_library_summary(path).map(Arc::new);
        if let Ok(mut cache) = self.library_cache.lock() {
            cache.insert(path.to_owned(), summary.clone());
        }
        summary
    }

    pub fn library_summary(&self, name: &str) -> Option<Arc<LibrarySummary>> {
        let path = self.libraries.get(name).cloned().or_else(|| {
            let stem = name.rsplit('/').next()?;
            self.libraries.get(stem).cloned()
        })?;
        self.library_summary_at(&path)
    }

    pub fn required_libraries(&self, seeds: &[String]) -> Vec<Arc<LibrarySummary>> {
        if seeds.is_empty() {
            return Vec::new();
        }
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        let mut out = Vec::new();
        for seed in seeds {
            if out.len() >= MAX_REQUIRED_LIBRARIES {
                break;
            }
            if !seen_names.insert(seed.clone()) || self.preloaded.contains(seed) {
                continue;
            }
            let Some(summary) = self.library_summary(seed) else {
                continue;
            };
            if !seen_paths.insert(summary.path.clone()) {
                continue;
            }
            let prefix = format!("{seed}-");
            let mut sub_queue: VecDeque<String> = summary
                .loads
                .iter()
                .chain(
                    summary
                        .requires
                        .iter()
                        .filter(|req| req.starts_with(&prefix)),
                )
                .cloned()
                .collect();
            out.push(summary);
            let mut sub_count = 0;
            while let Some(sub) = sub_queue.pop_front() {
                if out.len() >= MAX_REQUIRED_LIBRARIES || sub_count >= MAX_SUB_LIBRARIES {
                    break;
                }
                if !seen_names.insert(sub.clone()) || self.preloaded.contains(&sub) {
                    continue;
                }
                let Some(sub_summary) = self.library_summary(&sub) else {
                    continue;
                };
                if !seen_paths.insert(sub_summary.path.clone()) {
                    continue;
                }
                sub_count += 1;
                let prefixed = sub_summary
                    .requires
                    .iter()
                    .filter(|req| req.starts_with(&prefix));
                for req in sub_summary.loads.iter().chain(prefixed) {
                    if !seen_names.contains(req) && !self.preloaded.contains(req) {
                        sub_queue.push_back(req.clone());
                    }
                }
                out.push(sub_summary);
            }
        }
        out
    }

    fn lisp_source(&self, file: &str) -> Option<PathBuf> {
        let path = Path::new(file);
        if path.is_absolute() {
            let text = file.strip_suffix(".elc").unwrap_or(file);
            let text = text.strip_suffix(".el").unwrap_or(text);
            return ["el", "el.gz"]
                .iter()
                .map(|extension| PathBuf::from(format!("{text}.{extension}")))
                .find(|candidate| candidate.is_file());
        }
        let name = file.strip_suffix(".elc").unwrap_or(file);
        let name = name.strip_suffix(".el").unwrap_or(name);
        let base = Path::new(&self.data.lisp_directory);
        ["el", "el.gz"]
            .iter()
            .map(|extension| base.join(format!("{name}.{extension}")))
            .find(|candidate| candidate.is_file())
            .or_else(|| {
                let stem = Path::new(name).file_name()?.to_str()?;
                self.libraries.get(stem).cloned()
            })
    }

    pub fn c_source(&self, file: &str) -> Option<PathBuf> {
        let lisp = Path::new(&self.data.lisp_directory);
        let mut roots: Vec<PathBuf> = lisp.parent().map(Path::to_path_buf).into_iter().collect();
        roots.extend(self.data.source_directory.as_deref().map(PathBuf::from));
        roots
            .into_iter()
            .map(|root| root.join(file))
            .find(|path| path.is_file())
    }

    pub fn function_source(&self, name: &str) -> Source {
        let Some(function) = self.function(name) else {
            return Source::Unknown;
        };
        if let Some(alias) = &function.alias
            && alias != name
            && function.file.is_none()
        {
            return self.function_source(alias);
        }
        match (&function.kind[..], &function.file) {
            ("subr" | "special-form", Some(file)) => Source::C {
                file: file.clone(),
                path: self.c_source(file),
            },
            (_, Some(file)) => self.lisp_source(file).map_or(Source::Unknown, Source::Lisp),
            _ => Source::Unknown,
        }
    }

    pub fn variable_source(&self, name: &str) -> Source {
        let Some(file) = self
            .variable(name)
            .and_then(|variable| variable.file.as_ref())
        else {
            return Source::Unknown;
        };
        if file.ends_with(".c") {
            return Source::C {
                file: file.clone(),
                path: self.c_source(file),
            };
        }
        self.lisp_source(file).map_or(Source::Unknown, Source::Lisp)
    }

    pub fn stdlib_dir(&self, cache: &Path) -> PathBuf {
        cache.join("stdlib").join(&self.key)
    }

    pub fn openable(&self, source: &Path, cache: &Path) -> io::Result<PathBuf> {
        if source.extension().and_then(OsStr::to_str) == Some("elc") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Byte-compiled files cannot be opened as Lisp source",
            ));
        }
        let Some(name) = source.to_str().and_then(|text| text.strip_suffix(".gz")) else {
            return Ok(source.to_owned());
        };
        let relative = Path::new(name)
            .strip_prefix(&self.data.lisp_directory)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| {
                let mut hasher = Sha256::new();
                hasher.update(
                    source
                        .parent()
                        .unwrap_or(source)
                        .as_os_str()
                        .as_encoded_bytes(),
                );
                let dir = hex(&hasher.finalize()[..8]);
                Path::new("site")
                    .join(dir)
                    .join(Path::new(name).file_name().unwrap_or_default())
            });
        let source_meta = fs::metadata(source)?;
        let source_stamp = {
            let modified = source_meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or((0, 0), |dur| (dur.as_secs(), dur.subsec_nanos()));
            format!("{}:{}:{}", source_meta.len(), modified.0, modified.1)
        };
        let stamp_path = cache
            .join("elsmith")
            .join("stdlib-meta")
            .join(&self.key)
            .join(&relative);
        let target = self.stdlib_dir(cache).join(relative);
        if target.is_file()
            && fs::read_to_string(&stamp_path)
                .ok()
                .is_some_and(|saved| saved == source_stamp)
        {
            return Ok(target);
        }
        let mut text = Vec::new();
        flate2::read::GzDecoder::new(fs::File::open(source)?)
            .take((MAX_LIBRARY_BYTES + 1) as u64)
            .read_to_end(&mut text)?;
        if text.len() > MAX_LIBRARY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Decompressed Emacs Lisp library exceeds the size limit",
            ));
        }
        write_atomic(&target, &text, 0o444)?;
        let _ = write_atomic(&stamp_path, source_stamp.as_bytes(), 0o600);
        Ok(target)
    }
}

pub(crate) fn read_library_text(path: &Path) -> Option<String> {
    let file_name = path.file_name().and_then(OsStr::to_str)?;
    let bytes = if file_name.ends_with(".el.gz") {
        let mut out = Vec::new();
        let file = fs::File::open(path).ok()?;
        flate2::read::GzDecoder::new(file)
            .take((MAX_LIBRARY_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .ok()?;
        if out.len() > MAX_LIBRARY_BYTES {
            return None;
        }
        out
    } else if file_name.ends_with(".el") {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_LIBRARY_BYTES as u64 {
            return None;
        }
        fs::read(path).ok()?
    } else {
        return None;
    };
    String::from_utf8(bytes).ok()
}

fn read_library_summary(path: &Path) -> Option<LibrarySummary> {
    let file_name = path.file_name().and_then(OsStr::to_str)?;
    if file_name.ends_with(".elc") {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_LIBRARY_BYTES as u64 {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let (definitions, requires) = summarize_elc(&bytes);
        return Some(LibrarySummary {
            path: path.to_owned(),
            source_path: None,
            definitions,
            requires,
            loads: Vec::new(),
        });
    }
    let text = read_library_text(path)?;
    Some(summarize_source_library(path, &text))
}

fn library_stem(target: &str) -> &str {
    target
        .strip_suffix(".el.gz")
        .or_else(|| target.strip_suffix(".elc"))
        .or_else(|| target.strip_suffix(".el"))
        .unwrap_or(target)
}

fn summarize_source_library(path: &Path, text: &str) -> LibrarySummary {
    let tree = Tree::parse_str(text);
    let analysis = analyze(text, &tree);
    let line_ranges: Vec<(usize, usize)> = position::line_ranges(text).collect();
    let mut definitions: Vec<LibraryDefinition> = analysis
        .definitions
        .iter()
        .map(|definition| {
            let (usage, doc_span) = definition_usage_and_doc_span(text, &tree, definition);
            let doc = doc_span.map(|(start, end)| string_value(&text[start..end]));
            LibraryDefinition {
                name: definition.name.clone(),
                space: definition.space,
                kind: definition.kind.clone(),
                declaration: definition.declaration,
                selection: definition.selection,
                selection_range: IndexedRange::from_ranges(
                    text,
                    &line_ranges,
                    definition.selection,
                ),
                usage,
                doc,
            }
        })
        .collect();
    definitions.shrink_to_fit();
    let mut seen = HashSet::new();
    let mut requires = Vec::new();
    for import in &analysis.imports {
        let stem = library_stem(import.feature.as_deref().unwrap_or(&import.file));
        if !stem.is_empty() && seen.insert(stem.to_owned()) {
            requires.push(stem.to_owned());
        }
    }
    requires.shrink_to_fit();
    let mut loads = Vec::new();
    for file in &analysis.loads {
        let stem = library_stem(file);
        if !stem.is_empty() && !loads.iter().any(|load| load == stem) {
            loads.push(stem.to_owned());
        }
    }
    loads.shrink_to_fit();
    LibrarySummary {
        path: path.to_owned(),
        source_path: Some(path.to_owned()),
        definitions,
        requires,
        loads,
    }
}

fn zero_range() -> IndexedRange {
    let pos = IndexedPosition {
        line: 0,
        utf8: 0,
        utf16: 0,
        utf32: 0,
    };
    IndexedRange {
        start: pos,
        end: pos,
    }
}

fn elc_symbol(form: &Form, bytes: &[u8]) -> Option<String> {
    match form {
        Form::Atom {
            kind: Syntax::Symbol,
            start,
            end,
        } => std::str::from_utf8(&bytes[*start..*end])
            .ok()
            .map(str::to_owned),
        _ => None,
    }
}

fn elc_number(form: &Form, bytes: &[u8]) -> Option<i64> {
    match form {
        Form::Atom {
            kind: Syntax::Number,
            start,
            end,
        } => std::str::from_utf8(&bytes[*start..*end]).ok()?.parse().ok(),
        _ => None,
    }
}

fn elc_lazy_doc(bytes: &[u8], form: &Form) -> Option<String> {
    // Match `(#$ . OFFSET)` lazy docstring references in `.elc` files.
    let items = form.items()?;
    let [first, second, third] = items else {
        return None;
    };
    if !matches!(
        first,
        Form::Atom {
            kind: Syntax::Atom,
            start,
            end
        } if &bytes[*start..*end] == b"#$"
    ) || !matches!(
        second,
        Form::Atom {
            kind: Syntax::Dot,
            ..
        }
    ) {
        return None;
    }
    let offset = usize::try_from(elc_number(third, bytes)?).ok()?;
    let rest = bytes.get(offset..)?;
    // `#@N <doc>\x1f`: skip the `#@N ` prefix or read until `\x1f`.
    let start = if let Some(after) = rest.strip_prefix(b"#@") {
        let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
        let after_digits = after.get(digits..)?;
        if after_digits.first() == Some(&b' ') {
            2 + digits + 1
        } else {
            2 + digits
        }
    } else {
        0
    };
    let tail = rest.get(start..)?;
    let end = tail.iter().position(|&b| b == 0x1f)?;
    Some(String::from_utf8_lossy(&tail[..end]).into_owned())
}

fn split_elc_doc(name: &str, raw: String) -> (Option<String>, Option<String>) {
    if let Some((body, fn_line)) = raw.rsplit_once("\n\n(fn") {
        let usage = fn_line.trim().strip_suffix(')').map(|args| {
            let args = args.trim();
            if args.is_empty() {
                format!("({name})")
            } else {
                format!("({name} {args})")
            }
        });
        let doc = (!body.trim().is_empty()).then(|| body.to_owned());
        return (usage, doc);
    }
    if let Some(fn_line) = raw.trim().strip_prefix("(fn") {
        let usage = fn_line.strip_suffix(')').map(|args| {
            let args = args.trim();
            if args.is_empty() {
                format!("({name})")
            } else {
                format!("({name} {args})")
            }
        });
        return (usage, None);
    }
    (None, (!raw.trim().is_empty()).then_some(raw))
}

fn bytecode_usage(name: &str, bits: i64) -> Option<String> {
    if bits < 0 {
        return None;
    }
    let min = (bits & 0x7f) as usize;
    let max_nonrest = ((bits >> 8) & 0x7f) as usize;
    let has_rest = (bits & 0x80) != 0;
    if max_nonrest < min || max_nonrest > 64 {
        return None;
    }
    let mut parts = vec![name.to_owned()];
    for i in 1..=min {
        parts.push(format!("ARG{i}"));
    }
    if max_nonrest > min {
        parts.push("&optional".to_owned());
        for i in (min + 1)..=max_nonrest {
            parts.push(format!("ARG{i}"));
        }
    }
    if has_rest {
        parts.push("&rest".to_owned());
        parts.push("ARGS".to_owned());
    }
    Some(format!("({})", parts.join(" ")))
}

fn elc_bytecode_details(
    name: &str,
    form: &Form,
    bytes: &[u8],
) -> (&'static str, Option<String>, Option<String>) {
    let mut is_macro = false;
    let vector = match form {
        Form::Vector { items, .. } => Some(items.as_slice()),
        Form::Prefixed {
            prefix: Syntax::Quote,
            inner: Some(inner),
            ..
        } => match inner.as_ref() {
            Form::List { items, .. }
                if items
                    .first()
                    .and_then(|head| elc_symbol(head, bytes))
                    .as_deref()
                    == Some("macro") =>
            {
                is_macro = true;
                items.last().and_then(|tail| match tail {
                    Form::Vector { items, .. } => Some(items.as_slice()),
                    _ => None,
                })
            }
            _ => None,
        },
        Form::List { items, .. }
            if items
                .first()
                .and_then(|head| elc_symbol(head, bytes))
                .is_some_and(|head| matches!(head.as_str(), "cons" | "list"))
                && items
                    .get(1)
                    .and_then(Form::quoted)
                    .and_then(|sym| elc_symbol(sym, bytes))
                    .as_deref()
                    == Some("macro") =>
        {
            is_macro = true;
            items.get(2).and_then(|tail| match tail {
                Form::Vector { items, .. } => Some(items.as_slice()),
                _ => None,
            })
        }
        _ => None,
    };
    let kind = if is_macro { "defmacro" } else { "defun" };
    let Some(items) = vector else {
        return (kind, None, None);
    };
    let doc_raw = items.get(4).and_then(|item| match item {
        Form::Atom {
            kind: Syntax::String,
            start,
            end,
        } => std::str::from_utf8(&bytes[*start..*end])
            .ok()
            .map(string_value),
        other => elc_lazy_doc(bytes, other),
    });
    let (doc_usage, doc) = match doc_raw {
        Some(raw) => split_elc_doc(name, raw),
        None => (None, None),
    };
    let usage = doc_usage.or_else(|| {
        items
            .first()
            .and_then(|first| elc_number(first, bytes))
            .and_then(|bits| bytecode_usage(name, bits))
    });
    (kind, usage, doc)
}

pub(crate) fn summarize_elc(bytes: &[u8]) -> (Vec<LibraryDefinition>, Vec<String>) {
    let tree = Tree::parse(bytes);
    let mut definitions = Vec::new();
    let mut seen_defs: HashSet<(String, Space)> = HashSet::new();
    let mut requires = Vec::new();
    let mut seen_reqs = HashSet::new();
    let mut push_def =
        |name: String, space: Space, kind: &str, usage: Option<String>, doc: Option<String>| {
            if !name.is_empty() && seen_defs.insert((name.clone(), space)) {
                definitions.push(LibraryDefinition {
                    name,
                    space,
                    kind: kind.to_owned(),
                    declaration: false,
                    selection: (0, 0),
                    selection_range: zero_range(),
                    usage,
                    doc,
                });
            }
        };
    let mut push_req = |name: String| {
        if !name.is_empty() && seen_reqs.insert(name.clone()) {
            requires.push(name);
        }
    };
    for form in forms(&tree) {
        let Some(items) = form.items() else {
            continue;
        };
        let Some(head) = items.first().and_then(|head| elc_symbol(head, bytes)) else {
            continue;
        };
        match head.as_str() {
            "defalias" | "fset" => {
                if let Some(name) = items
                    .get(1)
                    .and_then(Form::quoted)
                    .and_then(|sym| elc_symbol(sym, bytes))
                {
                    let (kind, usage, mut doc) =
                        items.get(2).map_or(("defun", None, None), |val| {
                            elc_bytecode_details(&name, val, bytes)
                        });
                    if doc.is_none()
                        && let Some(extra) = items.get(3)
                    {
                        doc = match extra {
                            Form::Atom {
                                kind: Syntax::String,
                                start,
                                end,
                            } => std::str::from_utf8(&bytes[*start..*end])
                                .ok()
                                .map(string_value),
                            other => elc_lazy_doc(bytes, other),
                        };
                    }
                    push_def(name, Space::Function, kind, usage, doc);
                }
            }
            "defvar" | "defconst" | "defvar-local" => {
                if let Some(name) = items.get(1).and_then(|sym| elc_symbol(sym, bytes)) {
                    let doc = items.get(3).and_then(|item| match item {
                        Form::Atom {
                            kind: Syntax::String,
                            start,
                            end,
                        } => std::str::from_utf8(&bytes[*start..*end])
                            .ok()
                            .map(string_value),
                        other => elc_lazy_doc(bytes, other),
                    });
                    push_def(name, Space::Value, &head, None, doc);
                }
            }
            "custom-declare-variable" => {
                if let Some(name) = items
                    .get(1)
                    .and_then(Form::quoted)
                    .and_then(|sym| elc_symbol(sym, bytes))
                {
                    let doc = items.get(3).and_then(|item| match item {
                        Form::Atom {
                            kind: Syntax::String,
                            start,
                            end,
                        } => std::str::from_utf8(&bytes[*start..*end])
                            .ok()
                            .map(string_value),
                        other => elc_lazy_doc(bytes, other),
                    });
                    push_def(name, Space::Value, "defcustom", None, doc);
                }
            }
            "provide" => {
                if let Some(name) = items
                    .get(1)
                    .and_then(Form::quoted)
                    .and_then(|sym| elc_symbol(sym, bytes))
                {
                    push_def(name, Space::Feature, "provide", None, None);
                }
            }
            "require" => {
                if let Some(name) = items
                    .get(1)
                    .and_then(Form::quoted)
                    .and_then(|sym| elc_symbol(sym, bytes))
                {
                    push_req(name);
                }
            }
            "byte-code" => {
                if let Some(Form::Vector { items: consts, .. }) = items.get(2) {
                    let mut i = 0;
                    while i + 1 < consts.len() {
                        if let Some(sym) = elc_symbol(&consts[i], bytes) {
                            match sym.as_str() {
                                "custom-declare-variable" => {
                                    if let Some(name) = elc_symbol(&consts[i + 1], bytes) {
                                        push_def(name, Space::Value, "defcustom", None, None);
                                        i += 2;
                                        continue;
                                    }
                                }
                                "defvaralias" => {
                                    if let Some(name) = elc_symbol(&consts[i + 1], bytes) {
                                        push_def(name, Space::Value, "defvaralias", None, None);
                                        i += 2;
                                        continue;
                                    }
                                }
                                "defalias" => {
                                    if let Some(name) = elc_symbol(&consts[i + 1], bytes) {
                                        push_def(name, Space::Function, "defalias", None, None);
                                        i += 2;
                                        continue;
                                    }
                                }
                                "provide" => {
                                    if let Some(name) = elc_symbol(&consts[i + 1], bytes) {
                                        push_def(name, Space::Feature, "provide", None, None);
                                        i += 2;
                                        continue;
                                    }
                                }
                                _ => {}
                            }
                        }
                        i += 1;
                    }
                }
            }
            _ => {}
        }
    }
    definitions.shrink_to_fit();
    requires.shrink_to_fit();
    (definitions, requires)
}

pub fn c_definition(text: &str, name: &str, variable: bool) -> Option<(usize, usize)> {
    let needle = format!("(\"{name}\"");
    let mut from = 0;
    while let Some(found) = text[from..].find(&needle) {
        let at = from + found;
        let line_start = text[..at].rfind('\n').map_or(0, |index| index + 1);
        let prefix = text[line_start..at].trim();
        let matches = if variable {
            prefix.starts_with("DEFVAR_")
        } else {
            prefix == "DEFUN"
        };
        if matches {
            return Some((at + 1, at + 1 + name.len() + 2));
        }
        from = at + needle.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_c_definitions() {
        let text = "/* x */\nDEFUN (\"car\", Fcar, Scar, 1, 1, 0,\n  doc: /* x */)\n  DEFVAR_LISP (\"load-path\", Vload_path,\n";
        let (start, end) = c_definition(text, "car", false).unwrap();
        assert_eq!(&text[start..end], "\"car\"");
        let (start, end) = c_definition(text, "load-path", true).unwrap();
        assert_eq!(&text[start..end], "\"load-path\"");
        assert!(c_definition(text, "cdr", false).is_none());
        assert!(c_definition(text, "car", true).is_none());
    }

    #[test]
    fn rejects_relative_and_workspace_emacs() {
        let dir = tempfile::tempdir().unwrap();
        let err = locate_emacs(Some(Path::new("emacs")), None, &[]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let fake = dir.path().join("emacs");
        fs::write(&fake, "").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            locate_emacs(Some(&fake), None, &[]).unwrap(),
            fs::canonicalize(&fake).unwrap()
        );
    }

    #[test]
    fn summarizes_elc_definitions_docstrings_and_arity() {
        let elc = b";ELC\x17\0\0\0\n\
            #@35 Add A and B.\n\n(fn A B &optional C)\x1f\n\
            (require 'cl-lib)\n\
            (defvar elc-var 1)\n\
            (defalias 'elc-add #[770 \"\" [] 3 (#$ . 9)])\n\
            (defalias 'elc-mac '(macro . #[257 \"\" [] 2]))\n\
            (byte-code \"\" [custom-declare-variable elc-opt provide elc-demo] 2)\n";
        let (defs, reqs) = summarize_elc(elc);
        assert_eq!(reqs, vec!["cl-lib"]);
        let add = defs
            .iter()
            .find(|d| d.name == "elc-add" && d.space == Space::Function)
            .unwrap();
        assert_eq!(add.kind, "defun");
        assert_eq!(add.usage.as_deref(), Some("(elc-add A B &optional C)"));
        assert_eq!(add.doc.as_deref(), Some("Add A and B."));
        let mac = defs
            .iter()
            .find(|d| d.name == "elc-mac" && d.space == Space::Function)
            .unwrap();
        assert_eq!(mac.kind, "defmacro");
        assert_eq!(mac.usage.as_deref(), Some("(elc-mac ARG1)"));
        assert!(
            defs.iter()
                .any(|d| d.name == "elc-var" && d.space == Space::Value)
        );
        assert!(
            defs.iter()
                .any(|d| d.name == "elc-opt" && d.space == Space::Value)
        );
        assert!(
            defs.iter()
                .any(|d| d.name == "elc-demo" && d.space == Space::Feature)
        );
    }
}

#[cfg(test)]
mod batch4_tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    #[test]
    fn openable_rejects_oversized_gzip_and_refreshes_modified_source() {
        let dir = tempfile::tempdir().unwrap();
        let lisp = dir.path().join("lisp");
        let cache = dir.path().join("cache");
        fs::create_dir_all(&lisp).unwrap();
        let gz_path = lisp.join("demo.el.gz");

        let compress = |payload: &[u8]| {
            let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(payload).unwrap();
            enc.finish().unwrap()
        };

        let catalog = Catalog::from_data(
            PathBuf::from("/usr/bin/emacs"),
            "key1".to_owned(),
            dir.path().join("catalog.json"),
            Extracted {
                schema: SCHEMA,
                version: "31.1".to_owned(),
                lisp_directory: lisp.to_string_lossy().into_owned(),
                data_directory: String::new(),
                source_directory: None,
                load_path: vec![lisp.to_string_lossy().into_owned()],
                features: Vec::new(),
                loaded_during_extraction: Vec::new(),
                functions: Vec::new(),
                variables: Vec::new(),
            },
        );

        fs::write(&gz_path, compress(&vec![b'a'; MAX_LIBRARY_BYTES + 128])).unwrap();
        let err = catalog.openable(&gz_path, &cache).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        fs::write(&gz_path, compress(b"(defun demo-v1 () 1)\n")).unwrap();
        let extracted = catalog.openable(&gz_path, &cache).unwrap();
        assert_eq!(
            fs::read_to_string(&extracted).unwrap(),
            "(defun demo-v1 () 1)\n"
        );

        fs::write(&gz_path, compress(b"(defun demo-v2 () 222)\n")).unwrap();
        let refreshed = catalog.openable(&gz_path, &cache).unwrap();
        assert_eq!(
            fs::read_to_string(&refreshed).unwrap(),
            "(defun demo-v2 () 222)\n"
        );
    }
}
