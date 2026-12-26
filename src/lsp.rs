use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::capabilities::{self, Session};
use crate::catalog::{self, Catalog};
use crate::document::Documents;
use crate::framing;
use crate::intel::World;
use crate::lifecycle::{Event, Phase, Reply, Request, request_allowed, transition};
use crate::navigation::{self, Lines};
use crate::position::Position;
use crate::project::{self, DiagnosticFilter, DiagnosticsConfig, UserConfig};
use crate::semantic;
use crate::trust::{self, Trust};
use crate::workspace::Workspace;

mod diagnostics;
mod refactoring;

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub emacs: Option<PathBuf>,
    /// Codes from `--disable`, applied after every configuration layer.
    pub disabled: DiagnosticFilter,
}

enum Loader<T> {
    Idle,
    Running {
        handle: JoinHandle<(T, Vec<String>)>,
        previous: Option<T>,
    },
    Ready(T),
}

impl<T> Loader<T> {
    fn spawn(&mut self, handle: JoinHandle<(T, Vec<String>)>) {
        let previous = match std::mem::replace(self, Loader::Idle) {
            Loader::Ready(value) => Some(value),
            Loader::Running { previous, .. } => previous,
            Loader::Idle => None,
        };
        *self = Loader::Running { handle, previous };
    }

    fn is_ready(&self) -> bool {
        matches!(self, Loader::Ready(_))
    }

    fn is_finished(&self) -> bool {
        matches!(self, Loader::Running { handle, .. } if handle.is_finished())
    }

    fn finish(&mut self, log: &mut dyn Write) -> bool {
        if matches!(self, Loader::Running { .. }) {
            let Loader::Running { handle, previous } = std::mem::replace(self, Loader::Idle) else {
                unreachable!("the loader is running");
            };
            match handle.join() {
                Ok((value, messages)) => {
                    for message in messages {
                        let _ = writeln!(log, "{message}");
                    }
                    *self = Loader::Ready(value);
                    return true;
                }
                Err(_) => {
                    let _ = writeln!(log, "A background loader panicked");
                    if let Some(previous) = previous {
                        *self = Loader::Ready(previous);
                    }
                }
            }
        }
        false
    }

    fn get(&self) -> Option<&T> {
        match self {
            Loader::Ready(value)
            | Loader::Running {
                previous: Some(value),
                ..
            } => Some(value),
            _ => None,
        }
    }

    fn get_mut(&mut self) -> Option<&mut T> {
        match self {
            Loader::Ready(value) => Some(value),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(untagged)]
enum Id {
    Number(i64),
    String(String),
}

struct Server<'a> {
    phase: Phase,
    session: Option<Session>,
    documents: Documents,
    pending: HashMap<Id, Request>,
    workspaces: Vec<PathBuf>,
    config_dir: Option<PathBuf>,
    trust: Trust,
    log: &'a mut dyn Write,
    options: Options,
    client: Value,
    cache_dir: Option<PathBuf>,
    catalog: Loader<Option<Catalog>>,
    workspace: Loader<Workspace>,
    workspace_emacs_version: Option<String>,
    pending_changes: Vec<PathBuf>,
    semantic: HashMap<String, (String, Vec<u32>)>,
    result_ids: u64,
    diagnostics: diagnostics::Diagnostics,
    user_diagnostics: DiagnosticFilter,
    init_diagnostics: Option<DiagnosticsConfig>,
    client_diagnostics: Option<DiagnosticsConfig>,
    outbox: Vec<Value>,
    reload_environment: bool,
}

impl<'a> Server<'a> {
    fn new(log: &'a mut dyn Write, options: Options) -> Self {
        let config_dir = match trust::config_dir() {
            Ok(dir) => Some(dir),
            Err(err) => {
                let _ = writeln!(log, "Could not locate the trusted roots: {err}");
                None
            }
        };
        Self {
            phase: Phase::Fresh,
            session: None,
            documents: Documents::default(),
            pending: HashMap::new(),
            workspaces: Vec::new(),
            config_dir,
            trust: Trust::default(),
            log,
            options,
            client: Value::Null,
            cache_dir: catalog::cache_dir().ok(),
            catalog: Loader::Idle,
            workspace: Loader::Idle,
            workspace_emacs_version: None,
            pending_changes: Vec::new(),
            semantic: HashMap::new(),
            result_ids: 0,
            diagnostics: diagnostics::Diagnostics::default(),
            user_diagnostics: DiagnosticFilter::default(),
            init_diagnostics: None,
            client_diagnostics: None,
            outbox: Vec::new(),
            reload_environment: false,
        }
    }

    pub(super) fn diagnostic_filter(&self, uri: &str) -> DiagnosticFilter {
        let mut filter = url::Url::parse(uri)
            .ok()
            .and_then(|url| url.to_file_path().ok())
            .and_then(|path| {
                let canonical = std::fs::canonicalize(&path).unwrap_or(path);
                let workspace = self.workspace.get()?;
                workspace
                    .environments
                    .iter()
                    .filter(|env| canonical.starts_with(&env.root))
                    .max_by_key(|env| env.root.components().count())
                    .map(|env| env.diagnostics.clone())
            })
            .unwrap_or_else(|| self.user_diagnostics.clone());
        let mut notes = Vec::new();
        if let Some(config) = &self.init_diagnostics {
            filter.apply(config, &mut notes, "initializationOptions");
        }
        if let Some(config) = &self.client_diagnostics {
            filter.apply(config, &mut notes, "workspace/didChangeConfiguration");
        }
        filter.merge(&self.options.disabled);
        filter
    }

    fn user_config(&mut self) -> UserConfig {
        match self.config_dir.as_deref().map(UserConfig::load) {
            Some(Ok(config)) => config,
            Some(Err(err)) => {
                let _ = writeln!(self.log, "Could not read the user configuration: {err}");
                UserConfig::default()
            }
            None => UserConfig::default(),
        }
    }

    fn catalog_version(&self) -> Option<String> {
        self.catalog
            .get()
            .and_then(|catalog| catalog.as_ref())
            .map(|catalog| catalog.data.version.clone())
    }

    fn resolve_environments(
        &self,
        user: &UserConfig,
        emacs_version: Option<&str>,
    ) -> Vec<project::Environment> {
        self.workspaces
            .iter()
            .map(|root| {
                let inputs = project::Inputs {
                    user,
                    emacs_version,
                    trusted: self.trust.permits(root, &[]),
                    emacs_load_path: std::env::var_os("EMACSLOADPATH"),
                };
                project::resolve(root, &inputs)
            })
            .collect()
    }

    fn spawn_workspace(
        &mut self,
        environments: Vec<project::Environment>,
        emacs_version: Option<String>,
    ) {
        self.workspace_emacs_version = emacs_version;
        self.workspace.spawn(std::thread::spawn(move || {
            let workspace = Workspace::build(environments, true);
            let mut messages = Vec::new();
            for env in &workspace.environments {
                for note in &env.notes {
                    messages.push(format!("{}: {note}", env.root.display()));
                }
            }
            messages.push(format!(
                "Indexed {} files in {} workspace roots",
                workspace.len(),
                workspace.environments.len()
            ));
            (workspace, messages)
        }));
    }

    fn sync_workspace_emacs_version(&mut self) -> bool {
        let Some(version) = self.catalog_version() else {
            return false;
        };
        if self.workspace_emacs_version.as_deref() == Some(version.as_str())
            || self.workspace.get().is_none()
        {
            return false;
        }
        let user = self.user_config();
        let environments = self.resolve_environments(&user, Some(version.as_str()));
        if self
            .workspace
            .get()
            .is_some_and(|current| environments == current.environments)
        {
            self.workspace_emacs_version = Some(version);
            return false;
        }
        self.spawn_workspace(environments, Some(version));
        true
    }

    fn start_loaders(&mut self) {
        let user = self.user_config();
        let mut user_diagnostics = DiagnosticFilter::default();
        let mut notes = Vec::new();
        for key in &user.unknown.0 {
            notes.push(format!("config.toml key `{key}` is ignored"));
        }
        user_diagnostics.apply(&user.diagnostics, &mut notes, "config.toml");
        for note in notes {
            let _ = writeln!(self.log, "{note}");
        }
        self.user_diagnostics = user_diagnostics;
        let emacs_version = self.catalog_version();
        let explicit = self.options.emacs.clone();
        let configured = user.emacs_path.clone();
        let roots = self.workspaces.clone();
        let cache = self.cache_dir.clone();
        self.catalog.spawn(std::thread::spawn(move || {
            let mut messages = Vec::new();
            let emacs =
                match catalog::locate_emacs(explicit.as_deref(), configured.as_deref(), &roots) {
                    Ok(emacs) => emacs,
                    Err(err) => {
                        messages.push(format!("No Emacs catalog: {err}"));
                        return (None, messages);
                    }
                };
            let Some(cache) = cache else {
                messages.push("No Emacs catalog: no cache directory".to_owned());
                return (None, messages);
            };
            match Catalog::load_or_build(&emacs, &cache, false) {
                Ok(built) => {
                    messages.push(format!(
                        "Emacs catalog for {} ({}) {} in {} ms",
                        emacs.display(),
                        built.catalog.data.version,
                        if built.cached { "loaded" } else { "built" },
                        built.duration.as_millis()
                    ));
                    (Some(built.catalog), messages)
                }
                Err(err) => {
                    messages.push(format!("No Emacs catalog: {err}"));
                    (None, messages)
                }
            }
        }));
        let environments = self.resolve_environments(&user, emacs_version.as_deref());
        self.spawn_workspace(environments, emacs_version);
    }

    fn loaders_ready(&self) -> bool {
        self.catalog.is_ready() && self.workspace.is_ready()
    }

    fn ensure_loaded(&mut self) {
        let ready = self.loaders_ready();
        let mut reloaded = false;
        if std::mem::take(&mut self.reload_environment) {
            self.start_loaders();
            reloaded = true;
        }
        let catalog_finished = self.catalog.finish(self.log);
        let workspace_finished = self.workspace.finish(self.log);
        let version_reloaded = if self.sync_workspace_emacs_version() {
            self.workspace.finish(self.log);
            true
        } else {
            false
        };
        if let Some(workspace) = self.workspace.get_mut() {
            for path in self.pending_changes.drain(..) {
                workspace.mark_changed(path);
            }
            let updated = workspace.refresh();
            if workspace.take_touched() {
                self.diagnostics.check_all_on_edit();
            }
            if workspace.take_config_changed() {
                self.reload_environment = true;
                self.diagnostic_config_changed();
                if std::mem::take(&mut self.reload_environment) {
                    self.start_loaders();
                    self.catalog.finish(self.log);
                    self.workspace.finish(self.log);
                    self.update_static_diagnostics();
                    self.refresh_diagnostics();
                }
                return;
            }
            if updated > 0 || version_reloaded {
                self.dependencies_changed();
                return;
            }
        }
        if (reloaded || !ready || catalog_finished || workspace_finished) && self.loaders_ready() {
            self.update_static_diagnostics();
            self.refresh_diagnostics();
        }
    }

    fn tick(&mut self) {
        if !request_allowed(self.phase) {
            return;
        }
        self.check_trust(false);
        self.refresh_loaded();
        self.poll_oracle();
    }

    fn refresh_loaded(&mut self) {
        if self.catalog.is_finished() && self.catalog.finish(self.log) {
            self.update_static_diagnostics();
            self.refresh_diagnostics();
        }
        if self.workspace.is_finished() && self.workspace.finish(self.log) {
            self.update_static_diagnostics();
            self.refresh_diagnostics();
        }
        if self.loaders_ready() {
            if std::mem::take(&mut self.reload_environment) {
                self.start_loaders();
            } else if self.sync_workspace_emacs_version() {
                self.dependencies_changed();
            } else {
                self.ensure_loaded();
            }
        }
    }

    fn mark_changed(&mut self, uri: &str) {
        if let Some(path) = url::Url::parse(uri)
            .ok()
            .and_then(|url| url.to_file_path().ok())
        {
            match self.workspace.get_mut() {
                Some(workspace) => workspace.mark_changed(path),
                None => self.pending_changes.push(path),
            }
        }
    }

    fn world(&self) -> Option<World<'_>> {
        let session = self.session.as_ref()?;
        Some(World {
            documents: &self.documents,
            workspace: self.workspace.get(),
            catalog: self.catalog.get().and_then(Option::as_ref),
            cache: self.cache_dir.as_deref(),
            encoding: capabilities::position_encoding(session),
            client: &self.client,
        })
    }

    fn enter(&mut self, event: Event) -> bool {
        let Some(next) = transition(self.phase, event) else {
            return false;
        };
        self.phase = next;
        true
    }

    fn refresh_trust(&mut self) {
        if let Err(err) = self.trust.refresh(self.config_dir.as_deref()) {
            let _ = writeln!(self.log, "Could not read the trusted roots: {err}");
        }
        let trusted = self
            .workspaces
            .iter()
            .filter(|workspace| self.trust.permits(workspace, &[]))
            .count();
        let _ = writeln!(
            self.log,
            "Trust epoch {}, {trusted}/{} file workspace roots trusted",
            self.trust.epoch(),
            self.workspaces.len()
        );
    }

    fn initialize(&mut self, params: Value) -> Result<Value, (i32, &'static str)> {
        let capabilities = params
            .get("capabilities")
            .filter(|value| value.is_object())
            .ok_or((-32602, "Invalid initialize parameters"))?;
        if !self.enter(Event::Initialize) {
            return Err((-32600, "Initialize has already been received"));
        }
        self.workspaces = workspace_roots(&params);
        if let Some(config) = params
            .get("initializationOptions")
            .and_then(project::diagnostics_from_lsp_value)
        {
            let mut probe = DiagnosticFilter::default();
            let mut notes = Vec::new();
            probe.apply(&config, &mut notes, "initializationOptions");
            for note in notes {
                let _ = writeln!(self.log, "{note}");
            }
            if !config.ignored {
                self.init_diagnostics = Some(config);
            }
        }
        self.refresh_trust();
        self.client = capabilities.clone();
        let session = capabilities::negotiate(capabilities);
        let mut result = json!({
            "capabilities": {
                "positionEncoding": session.encoding,
                "textDocumentSync": {
                    "openClose": true,
                    "change": 2,
                    "save": {"includeText": false}
                },
                "documentSymbolProvider": true,
                "definitionProvider": true,
                "declarationProvider": true,
                "referencesProvider": true,
                "documentHighlightProvider": true,
                "foldingRangeProvider": true,
                "selectionRangeProvider": true,
                "renameProvider": if capabilities.pointer("/textDocument/rename/prepareSupport")
                    .and_then(Value::as_bool) == Some(true) {
                    json!({"prepareProvider": true})
                } else {
                    json!(true)
                },
                "documentFormattingProvider": true,
                "documentRangeFormattingProvider": true,
                "documentOnTypeFormattingProvider": {
                    "firstTriggerCharacter": "\n", "moreTriggerCharacter": [")", "]"]
                },
                "callHierarchyProvider": true,
                "hoverProvider": true,
                "completionProvider": {
                    "resolveProvider": true,
                    "triggerCharacters": ["(", "'", ":"]
                },
                "signatureHelpProvider": {
                    "triggerCharacters": ["(", " "],
                    "retriggerCharacters": [" "]
                },
                "semanticTokensProvider": {
                    "legend": {
                        "tokenTypes": semantic::TOKEN_TYPES,
                        "tokenModifiers": semantic::TOKEN_MODIFIERS
                    },
                    "range": true,
                    "full": {"delta": true}
                },
                "inlayHintProvider": {"resolveProvider": true},
                "workspaceSymbolProvider": true,
                "executeCommandProvider": {"commands": ["elsmith.expandMacro"]}
            },
            "serverInfo": {"name": "elsmith", "version": env!("CARGO_PKG_VERSION")}
        });
        if self.pull_diagnostics() {
            result["capabilities"]["diagnosticProvider"] = json!({
                "identifier": "elsmith", "interFileDependencies": true, "workspaceDiagnostics": true
            });
        }
        if self.has_capability("/workspace/workspaceFolders") {
            result["capabilities"]["workspace"] = json!({
                "workspaceFolders": {"supported": true, "changeNotifications": true}
            });
        }
        if self
            .client
            .pointer("/textDocument/codeAction/codeActionLiteralSupport")
            .is_some_and(Value::is_object)
        {
            result["capabilities"]["codeActionProvider"] = json!({
                "codeActionKinds": ["quickfix", "refactor.rewrite"], "resolveProvider": true
            });
        }
        self.session = Some(session);
        self.start_loaders();
        Ok(result)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, (i32, &'static str)> {
        if matches!(self.phase, Phase::Stopped | Phase::Exited) {
            return Err((-32600, "The server has shut down"));
        }
        if method == "initialize" {
            return self.initialize(params);
        }
        if !request_allowed(self.phase) {
            return Err((-32002, "The server is not initialized"));
        }
        match method {
            "shutdown" if empty_params(&params) && self.enter(Event::Shutdown) => {
                self.shutdown_diagnostics();
                self.stop_oracle((-32800, "The server has shut down"));
                Ok(Value::Null)
            }
            "shutdown" => Err((-32602, "Invalid shutdown parameters")),
            "textDocument/diagnostic" => {
                self.check_trust(false);
                self.refresh_loaded();
                self.diagnostic_request(&params)
            }
            "workspace/diagnostic" => {
                self.check_trust(false);
                self.refresh_loaded();
                self.workspace_diagnostics(&params)
            }
            "textDocument/codeAction" => {
                self.refresh_loaded();
                self.code_actions(&params)
            }
            "codeAction/resolve" => self.resolve_code_action(params),
            "textDocument/prepareRename"
            | "textDocument/rename"
            | "textDocument/formatting"
            | "textDocument/rangeFormatting"
            | "textDocument/onTypeFormatting"
            | "textDocument/prepareCallHierarchy"
            | "callHierarchy/incomingCalls"
            | "callHierarchy/outgoingCalls" => self.refactor(method, &params),
            "textDocument/documentSymbol"
            | "textDocument/documentHighlight"
            | "textDocument/foldingRange"
            | "textDocument/selectionRange" => self.navigate(method, &params),
            "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/references"
            | "textDocument/hover"
            | "textDocument/completion"
            | "completionItem/resolve"
            | "textDocument/signatureHelp"
            | "textDocument/semanticTokens/full"
            | "textDocument/semanticTokens/full/delta"
            | "textDocument/semanticTokens/range"
            | "textDocument/inlayHint"
            | "inlayHint/resolve"
            | "workspace/symbol" => {
                self.ensure_loaded();
                self.intelligence(method, params)
            }
            "workspace/executeCommand" => Err((-32602, "Unknown command")),
            _ => Err((-32601, "Method not found")),
        }
    }

    fn navigate(&self, method: &str, params: &Value) -> Result<Value, (i32, &'static str)> {
        const INVALID: (i32, &str) = (-32602, "Invalid parameters");
        let uri = params
            .pointer("/textDocument/uri")
            .and_then(Value::as_str)
            .ok_or(INVALID)?;
        let position = || {
            params
                .get("position")
                .and_then(|value| serde_json::from_value::<Position>(value.clone()).ok())
                .ok_or(INVALID)
        };
        let Some(document) = self.documents.get(uri) else {
            return Ok(json!([]));
        };
        let session = self.session.as_ref().ok_or(INVALID)?;
        let lines = Lines::new(&document.text, capabilities::position_encoding(session));
        let analysis = || document.analysis();
        Ok(match method {
            "textDocument/documentSymbol" => {
                navigation::document_symbols(&document.tree, &lines, analysis())
            }
            "textDocument/documentHighlight" => {
                navigation::highlight(&lines, analysis(), position()?)
            }
            "textDocument/foldingRange" => navigation::folding_ranges(&document.tree, &lines),
            _ => {
                let positions: Vec<Position> = params
                    .get("positions")
                    .and_then(|value| serde_json::from_value(value.clone()).ok())
                    .ok_or(INVALID)?;
                navigation::selection_ranges(&document.tree, &lines, &positions)
                    .unwrap_or(Value::Null)
            }
        })
    }

    fn intelligence(&mut self, method: &str, params: Value) -> Result<Value, (i32, &'static str)> {
        const INVALID: (i32, &str) = (-32602, "Invalid parameters");
        let uri = params
            .pointer("/textDocument/uri")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let position = || {
            params
                .get("position")
                .and_then(|value| serde_json::from_value::<Position>(value.clone()).ok())
                .ok_or(INVALID)
        };
        let additional = self
            .session
            .as_ref()
            .is_some_and(|session| session.additional_text_edits);
        let world = self.world().ok_or(INVALID)?;
        let range = |uri: &str| -> Option<(usize, usize)> {
            let text = &self.documents.get(uri)?.text;
            let lines = Lines::new(text, world.encoding);
            let read = |key: &str| {
                params
                    .pointer(&format!("/range/{key}"))
                    .and_then(|value| serde_json::from_value::<Position>(value.clone()).ok())
                    .and_then(|position| lines.offset(position))
            };
            Some((read("start")?, read("end").unwrap_or(text.len())))
        };
        match method {
            "completionItem/resolve" => {
                return Ok(world.resolve_completion(params.clone(), additional));
            }
            "inlayHint/resolve" => return Ok(world.resolve_inlay_hint(params.clone())),
            "workspace/symbol" => {
                let query = params.get("query").and_then(Value::as_str).ok_or(INVALID)?;
                return Ok(world.workspace_symbols(query));
            }
            _ => {}
        }
        let uri = uri.ok_or(INVALID)?;
        Ok(match method {
            "textDocument/definition" => world.definition(&uri, position()?, false),
            "textDocument/declaration" => world.definition(&uri, position()?, true),
            "textDocument/references" => {
                let include = params
                    .pointer("/context/includeDeclaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                world.references(&uri, position()?, include)
            }
            "textDocument/hover" => world.hover(&uri, position()?),
            "textDocument/completion" => world.completion(&uri, position()?),
            "textDocument/signatureHelp" => world.signature_help(&uri, position()?),
            "textDocument/inlayHint" => {
                let Some(range) = range(&uri) else {
                    return Ok(json!([]));
                };
                world.inlay_hints(&uri, range)
            }
            "textDocument/semanticTokens/range" => {
                let Some(range) = range(&uri) else {
                    return Ok(json!({"data": []}));
                };
                json!({"data": world.semantic_tokens(&uri, Some(range)).unwrap_or_default()})
            }
            _ => {
                let Some(data) = world.semantic_tokens(&uri, None) else {
                    return Ok(json!({"data": []}));
                };
                let previous = params
                    .get("previousResultId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.result_ids += 1;
                let id = self.result_ids.to_string();
                let delta = match (method, previous, self.semantic.get(&uri)) {
                    (
                        "textDocument/semanticTokens/full/delta",
                        Some(previous),
                        Some((last, old)),
                    ) if *last == previous => {
                        let prefix = old.iter().zip(&data).take_while(|(a, b)| a == b).count();
                        let suffix = old[prefix..]
                            .iter()
                            .rev()
                            .zip(data[prefix..].iter().rev())
                            .take_while(|(a, b)| a == b)
                            .count();
                        let edits = if old == &data {
                            json!([])
                        } else {
                            json!([{
                                "start": prefix,
                                "deleteCount": old.len() - prefix - suffix,
                                "data": data[prefix..data.len() - suffix],
                            }])
                        };
                        Some(json!({"resultId": id, "edits": edits}))
                    }
                    _ => None,
                };
                let result = delta.unwrap_or_else(|| json!({"resultId": id, "data": data}));
                self.semantic.insert(uri, (id, data));
                result
            }
        })
    }

    fn notify(&mut self, method: &str, params: Value) -> Option<Value> {
        if method == "initialized" && empty_params(&params) {
            self.enter(Event::Initialized);
            return None;
        }
        if !request_allowed(self.phase) {
            return None;
        }
        match method {
            "textDocument/didOpen"
            | "textDocument/didChange"
            | "textDocument/didSave"
            | "textDocument/didClose" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let applied = match method {
                    "textDocument/didOpen" => self.documents.open(params),
                    "textDocument/didChange" => {
                        let encoding = capabilities::position_encoding(self.session.as_ref()?);
                        self.documents.change(params, encoding)
                    }
                    "textDocument/didSave" => self.documents.save(params),
                    "textDocument/didClose" => self.documents.close(params),
                    _ => unreachable!(),
                };
                if let (Some(uri), Some(())) = (uri, applied) {
                    match method {
                        "textDocument/didOpen" => self.diagnostic_open(&uri),
                        "textDocument/didChange" => self.diagnostic_change(&uri),
                        "textDocument/didSave" => {
                            self.mark_changed(&uri);
                            self.diagnostic_save(&uri);
                        }
                        "textDocument/didClose" => {
                            self.semantic.remove(&uri);
                            self.mark_changed(&uri);
                            self.diagnostic_close(&uri);
                        }
                        _ => unreachable!(),
                    }
                } else {
                    let _ = writeln!(self.log, "Ignored invalid {method} notification");
                }
            }
            "workspace/didChangeWatchedFiles" => {
                if let Some(changes) = params.get("changes").and_then(Value::as_array) {
                    for uri in changes
                        .iter()
                        .filter_map(|change| change.get("uri").and_then(Value::as_str))
                    {
                        self.mark_changed(uri);
                    }
                    self.dependencies_changed();
                }
            }
            "workspace/didChangeConfiguration" => {
                let settings = params.get("settings");
                if let Some(config) = settings.and_then(project::diagnostics_from_lsp_value) {
                    let mut probe = DiagnosticFilter::default();
                    let mut notes = Vec::new();
                    probe.apply(&config, &mut notes, "workspace/didChangeConfiguration");
                    for note in notes {
                        let _ = writeln!(self.log, "{note}");
                    }
                    if !config.ignored {
                        self.client_diagnostics = Some(config);
                    }
                } else if settings.is_some_and(|value| value.is_object() || value.is_null()) {
                    self.client_diagnostics = None;
                }
                self.diagnostic_config_changed();
            }
            "workspace/didChangeWorkspaceFolders" => match folder_change(&params) {
                Some((added, removed)) => self.change_workspace_folders(added, &removed),
                None => {
                    let _ = writeln!(self.log, "Ignored invalid {method} notification");
                }
            },
            "window/workDoneProgress/cancel" => {
                if let Some(token) = params.get("token").and_then(Value::as_str) {
                    self.cancel_oracle(None, Some(token));
                }
            }
            "$/cancelRequest" => {
                let value = params.get("id")?;
                let id = serde_json::from_value(value.clone()).ok()?;
                if self.cancel_oracle(Some(&id), None) {
                    return None;
                }
                if matches!(
                    self.pending.remove(&id)?.claim(true),
                    Some(Reply::Cancelled)
                ) {
                    return Some(error(value, -32800, "Request cancelled"));
                }
            }
            "$/setTrace" => {
                if let Some(level @ ("off" | "messages" | "verbose")) =
                    params.get("value").and_then(Value::as_str)
                {
                    let _ = writeln!(self.log, "Client trace setting: {level}");
                }
            }
            _ => {}
        }
        None
    }

    fn change_workspace_folders(&mut self, added: Vec<PathBuf>, removed: &[PathBuf]) {
        let mut workspaces = self.workspaces.clone();
        workspaces.retain(|root| !removed.contains(root));
        for root in added {
            if !workspaces.contains(&root) {
                workspaces.push(root);
            }
        }
        if workspaces == self.workspaces {
            return;
        }
        self.workspaces = workspaces;
        self.reload_environment = true;
        self.diagnostic_config_changed();
    }

    fn dispatch(&mut self, message: Value) -> Dispatch {
        let raw_id = message.get("id");
        let id = raw_id.and_then(|value| serde_json::from_value::<Id>(value.clone()).ok());
        let valid_id = id.as_ref().and(raw_id).unwrap_or(&Value::Null);
        let method = message.get("method").and_then(Value::as_str);
        if method.is_none()
            && message.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && (message.get("result").is_some() ^ message.get("error").is_some())
            && let Some(Id::String(id)) = &id
            && self.diagnostic_response(id, message.get("result").is_some_and(Value::is_null))
        {
            return Dispatch::Continue;
        }
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || method.is_none()
            || (raw_id.is_some() && id.is_none())
            || message.get("result").is_some()
            || message.get("error").is_some()
        {
            return Dispatch::Reply(error(valid_id, -32600, "Invalid Request"));
        }
        let method = method.expect("a method was checked");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if let Some(id) = id {
            if self.pending.contains_key(&id) {
                return Dispatch::Reply(error(valid_id, -32600, "Duplicate request ID"));
            }
            self.pending.insert(id.clone(), Request::default());
            let result = if method == "workspace/executeCommand"
                && params.get("command").and_then(Value::as_str) == Some("elsmith.expandMacro")
                && request_allowed(self.phase)
            {
                match self.expand_macro(&params, id.clone(), valid_id.clone()) {
                    Ok(None) => return Dispatch::Continue,
                    Ok(Some(result)) => Ok(result),
                    Err(err) => Err(err),
                }
            } else {
                self.request(method, params)
            };
            let response = match result {
                Ok(result) => json!({"jsonrpc": "2.0", "id": valid_id, "result": result}),
                Err((code, message)) => error(valid_id, code, message),
            };
            if let Some(request) = self.pending.remove(&id)
                && matches!(request.claim(false), Some(Reply::Finished))
            {
                return Dispatch::Reply(response);
            }
            return Dispatch::Continue;
        }
        if method == "exit" && empty_params(&params) {
            let code = i32::from(!matches!(self.phase, Phase::Stopped));
            self.enter(Event::Exit);
            return Dispatch::Exit(code);
        }
        self.notify(method, params)
            .map_or(Dispatch::Continue, Dispatch::Reply)
    }
}

enum Dispatch {
    Continue,
    Reply(Value),
    Exit(i32),
}

fn empty_params(params: &Value) -> bool {
    params.is_null() || params.as_object().is_some_and(|object| object.is_empty())
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn to_path(value: &Value) -> Option<PathBuf> {
    let uri = url::Url::parse(value.as_str()?).ok()?;
    uri.to_file_path().ok()
}

/// The added and removed file folders of a `workspace/didChangeWorkspaceFolders` event.
fn folder_change(params: &Value) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    let folders = |key: &str| {
        let folders = params.get("event")?.get(key)?.as_array()?;
        let paths = folders
            .iter()
            .filter_map(|folder| folder.get("uri").and_then(to_path));
        Some(paths.collect())
    };
    Some((folders("added")?, folders("removed")?))
}

fn workspace_roots(params: &Value) -> Vec<PathBuf> {
    if let Some(folders) = params.get("workspaceFolders").and_then(Value::as_array) {
        folders
            .iter()
            .filter_map(|folder| folder.get("uri").and_then(to_path))
            .collect()
    } else if let Some(path) = params.get("rootUri").and_then(to_path) {
        vec![path]
    } else {
        params
            .get("rootPath")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .into_iter()
            .collect()
    }
}

/// The static diagnostics of `text`, resolved like the open buffer `uri` of a server session.
pub fn check_source(
    text: String,
    uri: &str,
    catalog: Option<&Catalog>,
    environment: Option<project::Environment>,
    filter: &DiagnosticFilter,
) -> Vec<Value> {
    CheckWorkspace::new(environment).check_source(text, uri, catalog, filter)
}

/// A shared, read-only index for checking successive documents.
pub struct CheckWorkspace(Option<Workspace>);

impl CheckWorkspace {
    pub fn new(environment: Option<project::Environment>) -> Self {
        Self(environment.map(|env| Workspace::build(vec![env], false)))
    }

    pub fn paths(environment: &project::Environment) -> io::Result<Vec<PathBuf>> {
        crate::workspace::check_paths(environment)
    }

    pub fn check_source(
        &self,
        text: String,
        uri: &str,
        catalog: Option<&Catalog>,
        filter: &DiagnosticFilter,
    ) -> Vec<Value> {
        let mut documents = Documents::default();
        documents.insert(uri.to_owned(), 0, text);
        let world = World {
            documents: &documents,
            workspace: self.0.as_ref(),
            catalog,
            cache: None,
            encoding: crate::position::Encoding::Utf16,
            client: &Value::Null,
        };
        let view = world.view(uri).expect("the document was inserted");
        crate::diagnostics::collect_with_filter(&world, view, filter)
            .0
            .into_iter()
            .map(|diagnostic| {
                let item = diagnostic.value;
                json!({
                    "Severity": if item["severity"] == 1 { "error" } else { "warning" },
                    "Source": item["source"],
                    "Code": item["code"],
                    "Line": item["range"]["start"]["line"],
                    "Character": item["range"]["start"]["character"],
                    "EndLine": item["range"]["end"]["line"],
                    "EndCharacter": item["range"]["end"]["character"],
                    "Message": item["message"]
                })
            })
            .collect()
    }
}

pub fn run(
    mut input: impl BufRead + Send + 'static,
    mut output: impl Write,
    log: &mut dyn Write,
    options: Options,
) -> io::Result<i32> {
    let (sender, receiver) = mpsc::sync_channel(16);
    std::thread::spawn(move || {
        loop {
            let frame = framing::read(&mut input);
            let done = !matches!(frame, Ok(Some(_)));
            if sender.send(frame).is_err() || done {
                break;
            }
        }
    });
    let mut server = Server::new(log, options);
    let idle_interval = Duration::from_millis(50);
    let oracle_interval = Duration::from_millis(10);
    let mut next_tick = Instant::now() + idle_interval;
    loop {
        match receiver.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
            Ok(frame) => {
                let Some(frame) = frame? else {
                    break;
                };
                match serde_json::from_slice::<Value>(&frame) {
                    Ok(message) => match server.dispatch(message) {
                        Dispatch::Continue => {}
                        Dispatch::Reply(response) => {
                            for queued in server.outbox.drain(..) {
                                framing::write(&mut output, &queued)?;
                            }
                            framing::write(&mut output, &response)?;
                        }
                        Dispatch::Exit(code) => {
                            for queued in server.outbox.drain(..) {
                                framing::write(&mut output, &queued)?;
                            }
                            return Ok(code);
                        }
                    },
                    Err(_) => {
                        framing::write(&mut output, &error(&Value::Null, -32700, "Parse error"))?
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if Instant::now() >= next_tick {
            server.tick();
            let interval = if server.oracle_pending() {
                oracle_interval
            } else {
                idle_interval
            };
            next_tick = Instant::now() + interval;
        }
        for message in server.outbox.drain(..) {
            framing::write(&mut output, &message)?;
        }
    }
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_cancellation_emits_one_error_and_suppresses_a_later_completion() {
        let mut log = io::sink();
        let mut server = Server::new(&mut log, Options::default());
        server.enter(Event::Initialize);
        server.enter(Event::Initialized);
        let id = Id::Number(3);
        server.pending.insert(id.clone(), Request::default());
        let cancel = json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": 3}});
        let Dispatch::Reply(response) = server.dispatch(cancel.clone()) else {
            panic!("the pending request should be cancelled");
        };
        assert_eq!(response, error(&json!(3), -32800, "Request cancelled"));
        assert!(server.pending.remove(&id).is_none());
        assert!(matches!(server.dispatch(cancel), Dispatch::Continue));
    }

    #[test]
    fn catalog_version_re_resolves_project_package_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".eask/29.4/elpa/old-1.0")).unwrap();
        std::fs::create_dir_all(root.join(".eask/30.1/elpa/new-1.0")).unwrap();
        std::fs::write(root.join("Eask"), "(package \"demo\" \"1\" \"d\")\n").unwrap();

        let mut log = io::sink();
        let mut server = Server::new(&mut log, Options::default());
        server.config_dir = None;
        server.workspaces = vec![root.clone()];
        let initial = server.resolve_environments(&UserConfig::default(), None);
        assert!(
            initial[0]
                .load_paths
                .iter()
                .any(|entry| entry.path == root.join(".eask/30.1/elpa/new-1.0"))
        );
        server.workspace = Loader::Ready(Workspace::build(initial, false));
        let catalog = Catalog::from_data(
            PathBuf::from("/usr/bin/emacs"),
            "test-key".to_owned(),
            root.join("catalog.json"),
            catalog::Extracted {
                schema: catalog::SCHEMA,
                version: "29.4".to_owned(),
                lisp_directory: String::new(),
                data_directory: String::new(),
                source_directory: None,
                load_path: Vec::new(),
                features: Vec::new(),
                loaded_during_extraction: Vec::new(),
                functions: Vec::new(),
                variables: Vec::new(),
            },
        );
        server.catalog = Loader::Ready(Some(catalog));

        server.ensure_loaded();

        let workspace = server.workspace.get().unwrap();
        assert!(
            workspace.environments[0]
                .load_paths
                .iter()
                .any(|entry| entry.path == root.join(".eask/29.4/elpa/old-1.0"))
        );
        assert!(
            workspace.environments[0]
                .load_paths
                .iter()
                .all(|entry| entry.path != root.join(".eask/30.1/elpa/new-1.0"))
        );
    }

    #[test]
    fn granting_trust_reloads_project_environment_on_tick() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let config_dir = tempfile::tempdir().unwrap();

        let mut log = io::sink();
        let mut server = Server::new(&mut log, Options::default());
        server.config_dir = Some(config_dir.path().to_owned());
        server.cache_dir = None;
        server.workspaces = vec![root.clone()];
        server.enter(Event::Initialize);
        server.enter(Event::Initialized);
        server.catalog = Loader::Ready(None);
        server.workspace = Loader::Ready(Workspace::build(Vec::new(), false));
        server.check_trust(false);
        assert!(!server.trust.permits(&root, &[]));
        let epoch_before = server.trust.epoch();

        trust::Allowlist::add(config_dir.path(), &root).unwrap();
        server.tick();

        assert!(server.trust.permits(&root, &[]));
        assert_eq!(server.trust.epoch(), epoch_before);
        assert!(!server.reload_environment);
        assert!(matches!(server.workspace, Loader::Running { .. }));
        server.ensure_loaded();
    }

    #[test]
    fn accepts_64_bit_ids_and_rejects_duplicate_pending_ids() {
        let mut log = io::sink();
        let mut server = Server::new(&mut log, Options::default());
        server.enter(Event::Initialize);
        server.enter(Event::Initialized);

        let large_id = i64::from(u32::MAX) + 42;
        server
            .pending
            .insert(Id::Number(large_id), Request::default());
        let duplicate = json!({
            "jsonrpc": "2.0",
            "id": large_id,
            "method": "shutdown",
            "params": null
        });
        let Dispatch::Reply(dup_reply) = server.dispatch(duplicate) else {
            panic!("duplicate pending ID must reply immediately");
        };
        assert_eq!(dup_reply["id"], json!(large_id));
        assert_eq!(dup_reply["error"]["code"], -32600);
        assert!(server.pending.contains_key(&Id::Number(large_id)));

        let cancel = json!({
            "jsonrpc": "2.0",
            "method": "$/cancelRequest",
            "params": {"id": large_id}
        });
        let Dispatch::Reply(cancelled) = server.dispatch(cancel) else {
            panic!("64-bit cancellation must reply");
        };
        assert_eq!(cancelled["id"], json!(large_id));
        assert_eq!(cancelled["error"]["code"], -32800);

        let shutdown = json!({
            "jsonrpc": "2.0",
            "id": large_id + 1,
            "method": "shutdown"
        });
        let Dispatch::Reply(ok) = server.dispatch(shutdown) else {
            panic!("64-bit shutdown must reply");
        };
        assert_eq!(ok["id"], json!(large_id + 1));
        assert_eq!(ok["result"], Value::Null);
    }

    #[test]
    fn non_object_lsp_diagnostics_logs_warning_without_clearing_existing_settings() {
        let mut init_log = Vec::new();
        {
            let mut server = Server::new(&mut init_log, Options::default());
            server.config_dir = None;
            let _ = server
                .initialize(json!({
                    "capabilities": {},
                    "initializationOptions": {"diagnostics": "bad"}
                }))
                .unwrap();
            assert!(server.init_diagnostics.is_none());
        }
        let init_logged = String::from_utf8(init_log).unwrap();
        assert!(
            init_logged.contains(
                "initializationOptions: `diagnostics` must be a JSON object and was ignored"
            ),
            "{init_logged}"
        );

        let mut log = Vec::new();
        {
            let mut server = Server::new(&mut log, Options::default());
            server.config_dir = None;
            server.enter(Event::Initialize);
            server.enter(Event::Initialized);
            server.catalog = Loader::Ready(None);
            server.workspace = Loader::Ready(Workspace::build(Vec::new(), false));

            server.notify(
                "workspace/didChangeConfiguration",
                json!({"settings": {"diagnostics": {"disabled": ["unused-local"]}}}),
            );
            assert_eq!(
                server
                    .client_diagnostics
                    .as_ref()
                    .map(|cfg| cfg.disabled.as_slice()),
                Some(&["unused-local".to_owned()][..])
            );
            assert!(
                server
                    .diagnostic_filter("file:///demo.el")
                    .is_disabled("unused-local")
            );

            for bad in [
                json!({"settings": {"diagnostics": "bad"}}),
                json!({"settings": {"diagnostics": null}}),
                json!({"settings": {"elsmith": {"diagnostics": false}}}),
            ] {
                server.notify("workspace/didChangeConfiguration", bad);
                assert_eq!(
                    server
                        .client_diagnostics
                        .as_ref()
                        .map(|cfg| cfg.disabled.as_slice()),
                    Some(&["unused-local".to_owned()][..])
                );
                assert!(
                    server
                        .diagnostic_filter("file:///demo.el")
                        .is_disabled("unused-local")
                );
            }
        }
        let logged = String::from_utf8(log).unwrap();
        assert_eq!(
            logged
                .matches(
                    "workspace/didChangeConfiguration: `diagnostics` must be a JSON object and was ignored"
                )
                .count(),
            3,
            "{logged}"
        );
    }

    #[test]
    fn settings_without_a_diagnostics_section_reset_the_client_layer_only() {
        let mut log = io::sink();
        let mut server = Server::new(&mut log, Options::default());
        server.config_dir = None;
        server.enter(Event::Initialize);
        server.enter(Event::Initialized);
        server.catalog = Loader::Ready(None);
        server.workspace = Loader::Ready(Workspace::build(Vec::new(), false));
        server.init_diagnostics =
            project::diagnostics_from_lsp_value(&json!({"diagnostics": {"disabled": ["arity"]}}));
        let disabled = |server: &Server, code: &str| {
            server
                .diagnostic_filter("file:///demo.el")
                .is_disabled(code)
        };
        for (params, kept) in [
            (json!({"settings": {}}), false),
            (json!({"settings": null}), false),
            (json!({"settings": {"elsmith": {}}}), false),
            (json!({"settings": {"other": 1}}), false),
            (json!({"settings": "bad"}), true),
            (json!({"settings": []}), true),
            (json!({}), true),
        ] {
            server.notify(
                "workspace/didChangeConfiguration",
                json!({"settings": {"diagnostics": {"disabled": ["unused-local"]}}}),
            );
            assert!(disabled(&server, "unused-local"));
            server.notify("workspace/didChangeConfiguration", params.clone());
            assert_eq!(disabled(&server, "unused-local"), kept, "{params}");
            assert!(disabled(&server, "arity"), "{params}");
        }
    }

    #[test]
    fn workspace_folder_changes_update_roots_and_reload_the_index() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let folder = |name: &str| {
            let dir = base.join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("lib.el"), format!("(defun {name}-fn () 1)\n")).unwrap();
            let uri = url::Url::from_directory_path(&dir).unwrap().to_string();
            (dir, json!({"uri": uri, "name": name}))
        };
        let (first, first_folder) = folder("first");
        let (second, second_folder) = folder("second");

        let mut log = io::sink();
        let mut server = Server::new(&mut log, Options::default());
        server.config_dir = None;
        server.cache_dir = None;
        let result = server
            .initialize(json!({
                "capabilities": {"workspace": {"workspaceFolders": true}},
                "workspaceFolders": [first_folder]
            }))
            .unwrap();
        assert_eq!(
            result["capabilities"]["workspace"]["workspaceFolders"],
            json!({"supported": true, "changeNotifications": true})
        );
        server.enter(Event::Initialized);
        let settle = |server: &mut Server| {
            server.ensure_loaded();
            assert!(server.loaders_ready());
        };
        let defined = |server: &Server, name: &str| {
            let workspace = server.workspace.get().unwrap();
            workspace.files_defining(name).count()
        };
        settle(&mut server);
        assert_eq!(defined(&server, "first-fn"), 1);
        assert_eq!(defined(&server, "second-fn"), 0);

        let change =
            |added: Value, removed: Value| json!({"event": {"added": added, "removed": removed}});
        server.notify(
            "workspace/didChangeWorkspaceFolders",
            change(json!([second_folder, first_folder]), json!([])),
        );
        assert_eq!(server.workspaces, vec![first.clone(), second.clone()]);
        settle(&mut server);
        assert_eq!(defined(&server, "first-fn"), 1);
        assert_eq!(defined(&server, "second-fn"), 1);

        server.notify(
            "workspace/didChangeWorkspaceFolders",
            change(json!([]), json!([first_folder])),
        );
        assert_eq!(server.workspaces, vec![second.clone()]);
        settle(&mut server);
        assert_eq!(defined(&server, "first-fn"), 0);
        assert_eq!(defined(&server, "second-fn"), 1);

        for ignored in [
            json!({}),
            json!({"event": {"added": [second_folder]}}),
            change(json!([{"name": "no uri"}]), json!([])),
            change(json!([second_folder]), json!([first_folder])),
        ] {
            server.notify("workspace/didChangeWorkspaceFolders", ignored);
            assert_eq!(server.workspaces, vec![second.clone()]);
            assert!(!server.reload_environment);
        }
    }

    #[test]
    fn unchanged_did_change_does_not_refresh_and_shutdown_drops_queued_server_requests() {
        let mut log = io::sink();
        let mut server = Server::new(&mut log, Options::default());
        server.config_dir = None;
        let _ = server
            .initialize(json!({
                "capabilities": {
                    "workspace": {"diagnostics": {"refreshSupport": true}},
                    "textDocument": {"diagnostic": {}}
                }
            }))
            .unwrap();
        server.enter(Event::Initialized);
        server.catalog = Loader::Ready(None);
        server.workspace = Loader::Ready(Workspace::build(Vec::new(), false));

        let uri = "file:///demo.el";
        server.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "emacs-lisp",
                    "version": 1,
                    "text": ";;; demo.el --- Demo -*- lexical-binding: t; -*-\n(defun demo (x)\n(let ((unused nil))\nx))\n"
                }
            }),
        );
        let refresh_id = server
            .outbox
            .drain(..)
            .find(|message| message["method"] == "workspace/diagnostic/refresh")
            .and_then(|message| message["id"].as_str().map(str::to_owned))
            .expect("didOpen with diagnostics must request refresh");
        // Acknowledge the initial refresh so a later refresh would be observable.
        assert!(server.diagnostic_response(&refresh_id, true));

        // Pure whitespace formatting preserves diagnostics and must not trigger refresh.
        server.notify(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 2},
                "contentChanges": [{
                    "text": ";;; demo.el --- Demo -*- lexical-binding: t; -*-\n(defun demo (x)\n  (let ((unused nil))\n    x))\n"
                }]
            }),
        );
        assert!(
            server.outbox.is_empty(),
            "unexpected outbox after unchanged didChange: {:?}",
            server.outbox
        );

        // A queued unsent server-to-client request must be dropped before replying to shutdown.
        server.refresh_diagnostics();
        assert_eq!(server.outbox.len(), 1);
        let Dispatch::Reply(response) = server.dispatch(json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "shutdown"
        })) else {
            panic!("shutdown must reply");
        };
        assert_eq!(response["result"], Value::Null);
        assert!(
            server.outbox.is_empty(),
            "shutdown must drop queued server requests: {:?}",
            server.outbox
        );

        // An already-sent refresh response arriving after shutdown must still be accepted cleanly.
        let mut server2 = Server::new(&mut log, Options::default());
        server2.config_dir = None;
        let _ = server2
            .initialize(json!({
                "capabilities": {
                    "workspace": {"diagnostics": {"refreshSupport": true}},
                    "textDocument": {"diagnostic": {}}
                }
            }))
            .unwrap();
        server2.enter(Event::Initialized);
        server2.refresh_diagnostics();
        let inflight_id = server2
            .outbox
            .drain(..)
            .next()
            .and_then(|message| message["id"].as_str().map(str::to_owned))
            .expect("refresh must be queued");
        let Dispatch::Reply(shutdown_reply) = server2.dispatch(json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "shutdown"
        })) else {
            panic!("shutdown must reply");
        };
        assert_eq!(shutdown_reply["result"], Value::Null);
        assert!(matches!(
            server2.dispatch(json!({
                "jsonrpc": "2.0",
                "id": inflight_id,
                "result": null
            })),
            Dispatch::Continue
        ));
    }
}
