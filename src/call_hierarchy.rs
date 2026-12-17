use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::analysis::{Occurrence, Role, Space, analyze, macro_definition};
use crate::catalog::Kind;
use crate::intel::{View, World};
use crate::navigation::Lines;
use crate::position::Position;
use crate::syntax::Tree;
use crate::workspace::{FileIndex, IndexedRange};

type Span = (usize, usize);

#[derive(Clone, Debug)]
struct Function {
    uri: String,
    name: String,
    range: Span,
    selection: Span,
    lsp_range: Value,
    lsp_selection: Value,
    binder: Option<usize>,
    body_start: usize,
}

impl Function {
    fn contains(&self, offset: usize) -> bool {
        self.body_start <= offset && offset < self.range.1
    }

    fn item(&self) -> Value {
        json!({
            "name": self.name,
            "kind": 12,
            "uri": self.uri,
            "range": self.lsp_range,
            "selectionRange": self.lsp_selection,
        })
    }
}

fn callable_kind(kind: &str) -> bool {
    matches!(
        kind,
        "defun"
            | "cl-defun"
            | "defsubst"
            | "cl-defsubst"
            | "iter-defun"
            | "cl-iter-defun"
            | "cl-defmethod"
    )
}

fn view_functions(world: &World, view: View<'_>) -> Vec<Function> {
    let lines = Lines::new(view.text, world.encoding);
    let mut items = Vec::new();
    for def in &view.analysis.definitions {
        if def.space != Space::Function || def.declaration || !callable_kind(&def.kind) {
            continue;
        }
        items.push(Function {
            uri: view.uri.to_owned(),
            name: def.name.clone(),
            range: def.range,
            selection: def.selection,
            lsp_range: lines.range(def.range.0, def.range.1),
            lsp_selection: lines.range(def.selection.0, def.selection.1),
            binder: None,
            body_start: def.range.0,
        });
    }
    for function in &view.analysis.local_functions {
        let binder = &view.analysis.binders[function.binder];
        if view
            .analysis
            .opaque
            .iter()
            .any(|&(start, end)| start <= binder.start && binder.end <= end)
        {
            continue;
        }
        items.push(Function {
            uri: view.uri.to_owned(),
            name: binder.name.clone(),
            range: function.range,
            selection: (binder.start, binder.end),
            lsp_range: lines.range(function.range.0, function.range.1),
            lsp_selection: lines.range(binder.start, binder.end),
            binder: Some(function.binder),
            body_start: function.body_start,
        });
    }
    items
}

struct Functions<'a> {
    open_views: Vec<View<'a>>,
    closed_files: Vec<&'a FileIndex>,
    globals: HashMap<String, Vec<Function>>,
    macros: HashSet<String>,
}

impl<'a> Functions<'a> {
    fn new(world: &World<'a>) -> Self {
        let mut open_views = world.open_views();
        open_views.sort_unstable_by_key(|view| view.uri);
        let mut closed_files = world.closed_files();
        closed_files.sort_unstable_by(|a, b| a.uri.cmp(&b.uri));
        let mut globals: HashMap<String, Vec<Function>> = HashMap::new();
        let mut macros = HashSet::new();
        for &view in &open_views {
            let lines = Lines::new(view.text, world.encoding);
            for def in &view.analysis.definitions {
                if def.space == Space::Function && macro_definition(&def.kind) {
                    macros.insert(def.name.clone());
                }
                if def.space != Space::Function || def.declaration || !callable_kind(&def.kind) {
                    continue;
                }
                let function = Function {
                    uri: view.uri.to_owned(),
                    name: def.name.clone(),
                    range: def.range,
                    selection: def.selection,
                    lsp_range: lines.range(def.range.0, def.range.1),
                    lsp_selection: lines.range(def.selection.0, def.selection.1),
                    binder: None,
                    body_start: def.range.0,
                };
                globals.entry(def.name.clone()).or_default().push(function);
            }
        }
        for &file in &closed_files {
            for def in &file.definitions {
                if def.space == Space::Function && macro_definition(&def.kind) {
                    macros.insert(def.name.clone());
                }
                if def.space != Space::Function || def.declaration || !callable_kind(&def.kind) {
                    continue;
                }
                let function = Function {
                    uri: file.uri.clone(),
                    name: def.name.clone(),
                    range: def.range,
                    selection: def.selection,
                    lsp_range: IndexedRange::to_lsp(def.full_range, world.encoding),
                    lsp_selection: IndexedRange::to_lsp(def.selection_range, world.encoding),
                    binder: None,
                    body_start: def.range.0,
                };
                globals.entry(def.name.clone()).or_default().push(function);
            }
        }
        Self {
            open_views,
            closed_files,
            globals,
            macros,
        }
    }

    fn target(
        &self,
        view_uri: &str,
        local_items: &[Function],
        occ: &Occurrence,
    ) -> Option<Function> {
        if occ.space != Space::Function || !occ.certain || occ.role == Role::Quoted {
            return None;
        }
        if let Some(id) = occ.binder {
            return local_items
                .iter()
                .find(|function| function.binder == Some(id))
                .cloned();
        }
        let functions = self.globals.get(occ.name.as_str())?;
        let mut here = functions.iter().filter(|function| function.uri == view_uri);
        if let Some(function) = here.next() {
            return here.next().is_none().then(|| function.clone());
        }
        (functions.len() == 1).then(|| functions[0].clone())
    }

    fn calls<'v>(&self, world: &World, view: View<'v>) -> Vec<&'v Occurrence> {
        let mut opaque = view.analysis.opaque.clone();
        opaque.extend(
            view.analysis
                .unmodeled_calls
                .iter()
                .filter_map(|&(site, range)| {
                    let occ = &view.analysis.occurrences[site];
                    (occ.binder.is_none()
                        && (self.macros.contains(occ.name.as_str())
                            || world.catalog.and_then(|catalog| catalog.kind(&occ.name))
                                == Some(Kind::Macro)))
                    .then_some(range)
                }),
        );
        view.analysis
            .calls
            .iter()
            .map(|&index| &view.analysis.occurrences[index])
            .filter(|occ| {
                occ.certain
                    && !opaque
                        .iter()
                        .any(|&(start, end)| start <= occ.start && occ.end <= end)
            })
            .collect()
    }

    fn owner(local_items: &[Function], offset: usize) -> Option<Function> {
        local_items
            .iter()
            .filter(|function| function.contains(offset))
            .min_by_key(|function| function.range.1 - function.range.0)
            .cloned()
    }
}

pub(crate) fn prepare(world: &World, uri: &str, position: Position) -> Option<Value> {
    let loaded = world.load_view(uri)?;
    let view = loaded.as_view();
    let offset = Lines::new(view.text, world.encoding).offset(position)?;
    let functions = Functions::new(world);
    let local_items = view_functions(world, view);
    let target = if let Some(occ) = view.analysis.occurrence_at(offset) {
        functions.target(view.uri, &local_items, occ)
    } else {
        Functions::owner(&local_items, offset)
    }?;
    Some(json!([target.item()]))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    uri: String,
    name: String,
    selection_range: Selection,
}

#[derive(Deserialize)]
struct Selection {
    start: Position,
    end: Position,
}

pub(crate) fn calls(world: &World, item: Item, incoming: bool) -> Option<Value> {
    let functions = Functions::new(world);
    let loaded = world.load_view(&item.uri)?;
    let view = loaded.as_view();
    let lines = Lines::new(view.text, world.encoding);
    let selection = (
        lines.offset(item.selection_range.start)?,
        lines.offset(item.selection_range.end)?,
    );
    let view_items = view_functions(world, view);
    let selected = view_items
        .iter()
        .find(|function| function.selection == selection && function.name == item.name)?
        .clone();
    let selected_key = (selected.uri.clone(), selected.selection);
    let mut grouped: BTreeMap<(String, Span), (Function, Vec<Value>)> = BTreeMap::new();
    let mut inspect_view = |file: View<'_>| {
        let local_items = view_functions(world, file);
        let file_lines = Lines::new(file.text, world.encoding);
        for occ in functions.calls(world, file) {
            let Some(owner) = Functions::owner(&local_items, occ.start) else {
                continue;
            };
            let Some(callee) = functions.target(file.uri, &local_items, occ) else {
                continue;
            };
            let (source, other) = if incoming {
                (callee, owner)
            } else {
                (owner, callee)
            };
            if (source.uri, source.selection) == selected_key {
                grouped
                    .entry((other.uri.clone(), other.selection))
                    .or_insert_with(|| (other, Vec::new()))
                    .1
                    .push(file_lines.range(occ.start, occ.end));
            }
        }
    };
    if !incoming || selected.binder.is_some() {
        inspect_view(view);
    } else {
        for &open in &functions.open_views {
            inspect_view(open);
        }
        for &closed in &functions.closed_files {
            if let Ok(text) = fs::read_to_string(&closed.path)
                && closed.may_mention(&text, &selected.name)
            {
                let tree = Tree::parse_str(&text);
                let analysis = analyze(&text, &tree);
                inspect_view(View {
                    uri: &closed.uri,
                    text: &text,
                    tree: &tree,
                    analysis: &analysis,
                });
            }
        }
    }
    let result: Vec<_> = grouped
        .into_values()
        .map(|(other, mut ranges)| {
            ranges.sort_by_key(|range| {
                (
                    range["start"]["line"].as_u64(),
                    range["start"]["character"].as_u64(),
                    range["end"]["line"].as_u64(),
                    range["end"]["character"].as_u64(),
                )
            });
            ranges.dedup();
            json!({(if incoming {"from"} else {"to"}): other.item(), "fromRanges": ranges})
        })
        .collect();
    Some(json!(result))
}
