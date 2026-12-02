use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::capabilities::{self, Session};
use crate::document::Documents;
use crate::framing;
use crate::lifecycle::{Event, Phase, Reply, Request, request_allowed, transition};
use crate::navigation::{self, Lines};
use crate::position::Position;
use crate::trust::{self, Trust};

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(untagged)]
enum Id {
    Number(i32),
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
}

impl<'a> Server<'a> {
    fn new(log: &'a mut dyn Write) -> Self {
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
        }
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
        self.refresh_trust();
        let session = capabilities::negotiate(capabilities);
        let result = json!({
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
                "selectionRangeProvider": true
            },
            "serverInfo": {"name": "elsmith", "version": env!("CARGO_PKG_VERSION")}
        });
        self.session = Some(session);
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
            "shutdown" if empty_params(&params) && self.enter(Event::Shutdown) => Ok(Value::Null),
            "shutdown" => Err((-32602, "Invalid shutdown parameters")),
            "textDocument/documentSymbol"
            | "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/references"
            | "textDocument/documentHighlight"
            | "textDocument/foldingRange"
            | "textDocument/selectionRange" => self.navigate(method, &params),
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
            return Ok(match method {
                "textDocument/definition" | "textDocument/declaration" => Value::Null,
                _ => json!([]),
            });
        };
        let session = self.session.as_ref().ok_or(INVALID)?;
        let lines = Lines::new(&document.text, capabilities::position_encoding(session));
        let analysis = || document.analysis();
        Ok(match method {
            "textDocument/documentSymbol" => {
                navigation::document_symbols(&document.text, &lines, analysis())
            }
            "textDocument/definition" => {
                navigation::definition(uri, &lines, analysis(), position()?, false)
            }
            "textDocument/declaration" => {
                navigation::definition(uri, &lines, analysis(), position()?, true)
            }
            "textDocument/references" => {
                let include = params
                    .pointer("/context/includeDeclaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                navigation::references(uri, &lines, analysis(), position()?, include)
            }
            "textDocument/documentHighlight" => {
                navigation::highlight(&lines, analysis(), position()?)
            }
            "textDocument/foldingRange" => {
                navigation::folding_ranges(&document.text, &document.tree, &lines)
            }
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

    fn notify(&mut self, method: &str, params: Value) -> Option<Value> {
        if method == "initialized" && empty_params(&params) {
            self.enter(Event::Initialized);
            return None;
        }
        if !request_allowed(self.phase) {
            return None;
        }
        match method {
            "textDocument/didOpen" => {
                self.check_sync(method, |server| server.documents.open(params))
            }
            "textDocument/didChange" => self.check_sync(method, |server| {
                let encoding = capabilities::position_encoding(server.session.as_ref()?);
                server.documents.change(params, encoding)
            }),
            "textDocument/didSave" => {
                self.check_sync(method, |server| server.documents.save(params))
            }
            "textDocument/didClose" => {
                self.check_sync(method, |server| server.documents.close(params))
            }
            "workspace/didChangeConfiguration" => self.refresh_trust(),
            "$/cancelRequest" => {
                let value = params.get("id")?;
                let id = serde_json::from_value(value.clone()).ok()?;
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

    fn check_sync(&mut self, method: &str, apply: impl FnOnce(&mut Self) -> Option<()>) {
        if apply(self).is_none() {
            let _ = writeln!(self.log, "Ignored invalid {method} notification");
        }
    }

    fn dispatch(&mut self, message: Value) -> Dispatch {
        let raw_id = message.get("id");
        let id = raw_id.and_then(|value| serde_json::from_value::<Id>(value.clone()).ok());
        let valid_id = id.as_ref().and(raw_id).unwrap_or(&Value::Null);
        let method = message.get("method").and_then(Value::as_str);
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
            self.pending.insert(id.clone(), Request::default());
            let response = match self.request(method, params) {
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

fn workspace_roots(params: &Value) -> Vec<PathBuf> {
    let to_path = |value: &Value| {
        let uri = url::Url::parse(value.as_str()?).ok()?;
        uri.to_file_path().ok()
    };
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

pub fn run(
    mut input: impl BufRead,
    mut output: impl Write,
    log: &mut dyn Write,
) -> io::Result<i32> {
    let mut server = Server::new(log);
    while let Some(frame) = framing::read(&mut input)? {
        match serde_json::from_slice::<Value>(&frame) {
            Ok(message) => match server.dispatch(message) {
                Dispatch::Continue => {}
                Dispatch::Reply(response) => framing::write(&mut output, &response)?,
                Dispatch::Exit(code) => return Ok(code),
            },
            Err(_) => framing::write(&mut output, &error(&Value::Null, -32700, "Parse error"))?,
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
        let mut server = Server::new(&mut log);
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
}
