use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::analysis::{
    Occurrence, Origin, Role, Space, analyze, can_rename_local_at, macro_definition, symbol_name,
};
use crate::catalog::Kind;
use crate::intel::{View, World};
use crate::navigation::Lines;
use crate::position::Position;
use crate::syntax::{Kind as Syntax, Node, Tree};
use crate::workspace::round_trips;

type Span = (usize, usize);
type Edits = Vec<(String, Vec<Value>)>;

fn path_of(uri: &str) -> Option<PathBuf> {
    let path = url::Url::parse(uri).ok()?.to_file_path().ok()?;
    Some(fs::canonicalize(&path).unwrap_or(path))
}

fn editable(world: &World, view: View) -> bool {
    if !round_trips(view.text.as_bytes()) {
        return false;
    }
    let opened = world.documents.get(view.uri).is_some();
    let Some(path) = path_of(view.uri) else {
        return opened && view.uri.starts_with("untitled:");
    };
    match fs::metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= 16 * 1024 * 1024 => {
            let Ok(file) = fs::File::open(path) else {
                return false;
            };
            let mut bytes = Vec::new();
            file.take(16 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .is_ok()
                && bytes.len() <= 16 * 1024 * 1024
                && round_trips(&bytes)
                && (opened || bytes == view.text.as_bytes())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => opened,
        _ => false,
    }
}

fn plain_name(name: &str) -> bool {
    if name.is_empty()
        || name == "_"
        || name.starts_with(['&', ':'])
        || name
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || "\"'\\;`#,()[]".contains(ch))
    {
        return false;
    }
    let tree = Tree::parse_str(name);
    matches!(tree.root.children.as_slice(), [token] if token.kind == Syntax::Symbol && !token.error)
        && symbol_name(name, &[]).is_some_and(|(_, constant)| !constant)
}

fn regular(occurrence: &Occurrence) -> bool {
    occurrence.certain
        && !occurrence.dynamic
        && occurrence.surface == occurrence.name
        && occurrence.role != Role::Quoted
}

fn contains_name(node: &Node, start: usize, view: View, range: Span, names: &[&str]) -> bool {
    if start >= range.1 || start + node.len <= range.0 {
        return false;
    }
    if node.kind == Syntax::Symbol {
        return symbol_name(
            &view.text[start..start + node.len],
            &view.analysis.shorthands,
        )
        .is_some_and(|(name, _)| names.contains(&name.as_str()));
    }
    let mut offset = start;
    node.children.iter().any(|child| {
        let found = contains_name(child, offset, view, range, names);
        offset += child.len;
        found
    })
}

fn enclosing_form(tree: &Tree, offset: usize) -> Option<Span> {
    let mut start = 0;
    for node in &tree.root.children {
        let end = start + node.len;
        if start <= offset && offset < end && !node.kind.is_trivia() {
            return Some((start, end));
        }
        start = end;
    }
    None
}

fn overlaps(a: Span, b: Span) -> bool {
    a.0 < b.1 && b.0 < a.1
}

fn known_function_without_catalog(name: &str) -> bool {
    matches!(
        name,
        "list"
            | "cons"
            | "car"
            | "cdr"
            | "funcall"
            | "apply"
            | "message"
            | "identity"
            | "+"
            | "-"
            | "*"
            | "/"
            | "="
            | "eq"
            | "equal"
            | "1+"
            | "1-"
            | "ignore"
            | "not"
            | "vector"
            | "values"
    )
}

fn opaque_mentions(
    world: &World,
    open_views: &[View],
    open_paths: &HashSet<PathBuf>,
    view: View,
    region: Span,
    names: &[&str],
) -> bool {
    let mentions =
        |range| overlaps(region, range) && contains_name(&view.tree.root, 0, view, range, names);
    if view.analysis.opaque.iter().copied().any(mentions) {
        return true;
    }
    view.analysis.unmodeled_calls.iter().any(|&(site, range)| {
        let occ = &view.analysis.occurrences[site];
        if occ.binder.is_some() || !mentions((occ.end, range.1)) {
            return false;
        }
        let head = &occ.name;
        let mut ordinary = false;
        for other in open_views {
            for definition in &other.analysis.definitions {
                if definition.space == Space::Function
                    && !definition.declaration
                    && definition.name == *head
                {
                    if macro_definition(&definition.kind) {
                        return true;
                    }
                    ordinary = true;
                }
            }
        }
        for file in world.closed_files_defining(head, open_paths) {
            for definition in &file.definitions {
                if definition.space == Space::Function
                    && !definition.declaration
                    && definition.name == *head
                {
                    if macro_definition(&definition.kind) {
                        return true;
                    }
                    ordinary = true;
                }
            }
        }
        match world.catalog.and_then(|catalog| catalog.kind(head)) {
            Some(Kind::Macro | Kind::SpecialForm) => true,
            Some(Kind::Function | Kind::Subr) => {
                matches!(head.as_str(), "eval" | "eval-region")
            }
            None => !ordinary && !known_function_without_catalog(head),
        }
    })
}

fn special(world: &World, open_views: &[View], open_paths: &HashSet<PathBuf>, name: &str) -> bool {
    world
        .catalog
        .and_then(|catalog| catalog.variable(name))
        .is_some_and(|var| var.special)
        || open_views.iter().any(|view| {
            view.analysis
                .definitions
                .iter()
                .any(|def| def.space == Space::Value && def.name == name)
        })
        || world
            .closed_files_defining(name, open_paths)
            .iter()
            .any(|file| {
                file.definitions
                    .iter()
                    .any(|def| def.space == Space::Value && def.name == name)
            })
}

fn selected_spans<'a>(occurrences: impl Iterator<Item = &'a Occurrence>) -> Option<Vec<Span>> {
    let mut spans = occurrences
        .map(|occ| regular(occ).then_some((occ.start, occ.end)))
        .collect::<Option<Vec<_>>>()?;
    spans.sort_unstable();
    spans.dedup();
    Some(spans)
}

fn span_edits(world: &World, text: &str, spans: &[Span], name: &str) -> Vec<Value> {
    let lines = Lines::new(text, world.encoding);
    spans
        .iter()
        .map(|&(start, end)| json!({"range": lines.range(start, end), "newText": name}))
        .collect()
}

fn output(world: &World, edits: Edits) -> Value {
    let versioned = world
        .client
        .pointer("/workspace/workspaceEdit/documentChanges")
        .and_then(Value::as_bool)
        == Some(true);
    if versioned {
        json!({"documentChanges": edits.into_iter().map(|(uri, edits)| json!({
            "textDocument": {
                "uri": uri,
                "version": world.documents.get(&uri).map(|document| document.version)
            },
            "edits": edits,
        })).collect::<Vec<_>>()})
    } else {
        json!({"changes": edits.into_iter().collect::<BTreeMap<_, _>>()})
    }
}

fn global_reference(occ: &Occurrence, name: &str) -> bool {
    occ.space == Space::Function
        && occ.name == name
        && occ.binder.is_none()
        && occ.role != Role::Quoted
}

fn global_edits(
    world: &World,
    open_views: &[View],
    open_paths: &HashSet<PathBuf>,
    target: &Occurrence,
    new_name: Option<&str>,
) -> Option<Edits> {
    if target.space != Space::Function
        || known_function_without_catalog(&target.name)
        || world
            .catalog
            .is_some_and(|catalog| catalog.function(&target.name).is_some())
    {
        return None;
    }
    let workspace = world.workspace?;
    if workspace.has_unindexed_sources()
        || workspace
            .files()
            .any(|file| !file.dependency && !file.round_trips)
    {
        return None;
    }
    let mut definitions: Vec<(&Origin, &str)> = Vec::new();
    for view in open_views {
        for def in &view.analysis.definitions {
            if def.space == Space::Function && def.name == target.name && !def.declaration {
                definitions.push((&def.origin, def.kind.as_str()));
            }
        }
    }
    for file in world.closed_files_defining(&target.name, open_paths) {
        for def in &file.definitions {
            if def.space == Space::Function && def.name == target.name && !def.declaration {
                definitions.push((&def.origin, def.kind.as_str()));
            }
        }
    }
    if definitions.len() != 1 {
        return None;
    }
    let (origin, kind) = definitions[0];
    if *origin != Origin::Direct
        || !matches!(kind, "defun" | "cl-defun" | "defsubst" | "cl-defsubst")
    {
        return None;
    }
    let closed_files = world.closed_files();
    if let Some(name) = new_name
        && name != target.name
    {
        if known_function_without_catalog(name)
            || world
                .catalog
                .is_some_and(|catalog| catalog.function(name).is_some())
            || open_views.iter().any(|view| {
                view.analysis
                    .occurrences
                    .iter()
                    .any(|occ| global_reference(occ, name))
                    || view
                        .analysis
                        .definitions
                        .iter()
                        .any(|def| def.space == Space::Function && def.name == name)
            })
            || world
                .closed_files_defining(name, open_paths)
                .iter()
                .any(|file| {
                    file.definitions
                        .iter()
                        .any(|def| def.space == Space::Function && def.name == name)
                })
        {
            return None;
        }
        for file in &closed_files {
            let Ok(text) = fs::read_to_string(&file.path) else {
                continue;
            };
            if !file.may_mention(&text, name) {
                continue;
            }
            let tree = Tree::parse_str(&text);
            let analysis = analyze(&text, &tree);
            if analysis
                .occurrences
                .iter()
                .any(|occ| global_reference(occ, name))
            {
                return None;
            }
        }
    }
    let mut edits = Vec::new();
    let mut paths = HashSet::new();
    let mut visit_view = |view: View<'_>| -> Option<()> {
        if opaque_mentions(
            world,
            open_views,
            open_paths,
            view,
            (0, view.text.len()),
            &[&target.name],
        ) {
            return None;
        }
        let spans = selected_spans(
            view.analysis
                .occurrences
                .iter()
                .filter(|occ| global_reference(occ, &target.name)),
        )?;
        if spans.is_empty() {
            return Some(());
        }
        let path = path_of(view.uri)?;
        if !workspace
            .environments
            .iter()
            .any(|env| path.starts_with(&env.root) && !env.is_ignored(&path))
            || workspace
                .by_uri(view.uri)
                .is_some_and(|file| file.dependency)
            || !paths.insert(path)
            || !editable(world, view)
            || view.tree.errors() > 0
        {
            return None;
        }
        if let Some(name) = new_name {
            if symbol_name(name, &view.analysis.shorthands)?.0 != name {
                return None;
            }
            if !checked_replacement(view, &spans, name, |occ| global_reference(occ, name)) {
                return None;
            }
            edits.push((
                view.uri.to_owned(),
                span_edits(world, view.text, &spans, name),
            ));
        } else {
            edits.push((view.uri.to_owned(), Vec::new()));
        }
        Some(())
    };
    for &view in open_views {
        visit_view(view)?;
    }
    for file in &closed_files {
        let Ok(text) = fs::read_to_string(&file.path) else {
            continue;
        };
        if !file.may_mention(&text, &target.name) {
            continue;
        }
        let tree = Tree::parse_str(&text);
        let analysis = analyze(&text, &tree);
        visit_view(View {
            uri: &file.uri,
            text: &text,
            tree: &tree,
            analysis: &analysis,
        })?;
    }
    (!edits.is_empty()).then_some(edits)
}

fn checked_replacement(
    view: View,
    spans: &[Span],
    name: &str,
    matches: impl Fn(&Occurrence) -> bool,
) -> bool {
    let mut text = view.text.to_owned();
    for &(start, end) in spans.iter().rev() {
        text.replace_range(start..end, name);
    }
    let tree = Tree::parse_str(&text);
    let analysis = analyze(&text, &tree);
    let mut delta = 0isize;
    spans.iter().all(|&(start, end)| {
        let mapped = start.checked_add_signed(delta).expect("sorted edit spans");
        delta += name.len() as isize - (end - start) as isize;
        analysis.occurrences.iter().any(|occ| {
            occ.start == mapped && occ.end == mapped + name.len() && regular(occ) && matches(occ)
        })
    })
}

pub(crate) fn request(
    world: &World,
    uri: &str,
    position: Position,
    new_name: Option<&str>,
) -> Option<Value> {
    let loaded = world.load_view(uri)?;
    let view = loaded.as_view();
    let lines = Lines::new(view.text, world.encoding);
    let offset = lines.offset(position)?;
    let target = view.analysis.occurrence_at(offset)?;
    if !regular(target)
        || !plain_name(&target.name)
        || !editable(world, view)
        || new_name.is_some_and(|name| !plain_name(name))
    {
        return None;
    }
    let open_views = world.open_views();
    let open_paths = world.open_paths();
    let edits = if let Some(id) = target.binder {
        let binder = &view.analysis.binders[id];
        let region = enclosing_form(view.tree, binder.start)?;
        let name = new_name.unwrap_or(&target.name);
        if view.tree.errors() > 0
            || view.analysis.keyword_binders.contains(&id)
            || (binder.space == Space::Value
                && (special(world, &open_views, &open_paths, &target.name)
                    || special(world, &open_views, &open_paths, name)))
            || opaque_mentions(
                world,
                &open_views,
                &open_paths,
                view,
                region,
                &[&target.name, name],
            )
            || symbol_name(name, &view.analysis.shorthands)?.0 != name
            || !can_rename_local_at(view.text, view.tree, view.analysis, target, name)
        {
            return None;
        }
        let spans = selected_spans(view.analysis.related(target))?;
        if let Some(name) = new_name {
            if !checked_replacement(view, &spans, name, |occ| {
                occ.binder == Some(id) && occ.space == target.space && occ.name == name
            }) {
                return None;
            }
            vec![(
                view.uri.to_owned(),
                span_edits(world, view.text, &spans, name),
            )]
        } else {
            vec![(view.uri.to_owned(), Vec::new())]
        }
    } else {
        global_edits(world, &open_views, &open_paths, target, new_name)?
    };
    if new_name.is_none() {
        return Some(json!({
            "range": lines.range(target.start, target.end),
            "placeholder": target.surface,
        }));
    }
    Some(output(world, edits))
}
