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
use crate::syntax::{Kind as Syntax, Node, Tree, coding_cookie};

type Span = (usize, usize);
type Edits<'a> = Vec<(View<'a>, Vec<Span>)>;

fn path_of(uri: &str) -> Option<PathBuf> {
    let path = url::Url::parse(uri).ok()?.to_file_path().ok()?;
    Some(fs::canonicalize(&path).unwrap_or(path))
}

fn round_trips(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
        && !bytes.contains(&0)
        && !bytes.starts_with(b"\xef\xbb\xbf")
        && coding_cookie(bytes).is_none_or(|name| name.to_ascii_lowercase().starts_with(b"utf-8"))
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
    views: &[View],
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
        let definitions = views
            .iter()
            .flat_map(|other| &other.analysis.definitions)
            .filter(|def| def.space == Space::Function && !def.declaration && def.name == *head);
        for definition in definitions {
            if macro_definition(&definition.kind) {
                return true;
            }
            ordinary = true;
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

fn special(world: &World, views: &[View], name: &str) -> bool {
    world
        .catalog
        .and_then(|catalog| catalog.variable(name))
        .is_some_and(|var| var.special)
        || views.iter().any(|view| {
            view.analysis
                .definitions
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

fn output(world: &World, edits: Edits, name: &str) -> Value {
    let versioned = world
        .client
        .pointer("/workspace/workspaceEdit/documentChanges")
        .and_then(Value::as_bool)
        == Some(true);
    let per_document = edits.into_iter().map(|(view, spans)| {
        let lines = Lines::new(view.text, world.encoding);
        let edits = spans
            .into_iter()
            .map(|(start, end)| json!({"range": lines.range(start, end), "newText": name}))
            .collect::<Vec<_>>();
        (view.uri, edits)
    });
    if versioned {
        json!({"documentChanges": per_document.map(|(uri, edits)| json!({
            "textDocument": {
                "uri": uri,
                "version": world.documents.get(uri).map(|document| document.version)
            },
            "edits": edits,
        })).collect::<Vec<_>>()})
    } else {
        json!({"changes": per_document.collect::<BTreeMap<_, _>>()})
    }
}

fn global_reference(occ: &Occurrence, name: &str) -> bool {
    occ.space == Space::Function
        && occ.name == name
        && occ.binder.is_none()
        && occ.role != Role::Quoted
}

fn global_edits<'a>(
    world: &World<'a>,
    views: &[View<'a>],
    target: &Occurrence,
    new_name: Option<&str>,
) -> Option<Edits<'a>> {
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
            .any(|file| !file.dependency && !round_trips(file.text.as_bytes()))
    {
        return None;
    }
    let mut definitions = views
        .iter()
        .flat_map(|view| view.analysis.definitions.iter())
        .filter(|def| def.space == Space::Function && def.name == target.name && !def.declaration);
    let definition = definitions.next()?;
    if definitions.next().is_some()
        || definition.origin != Origin::Direct
        || !matches!(
            definition.kind.as_str(),
            "defun" | "cl-defun" | "defsubst" | "cl-defsubst"
        )
    {
        return None;
    }
    if let Some(name) = new_name
        && name != target.name
        && (known_function_without_catalog(name)
            || world
                .catalog
                .is_some_and(|catalog| catalog.function(name).is_some())
            || views.iter().any(|view| {
                view.analysis
                    .occurrences
                    .iter()
                    .any(|occ| global_reference(occ, name))
                    || view
                        .analysis
                        .definitions
                        .iter()
                        .any(|def| def.space == Space::Function && def.name == name)
            }))
    {
        return None;
    }
    let mut edits = Vec::new();
    let mut paths = HashSet::new();
    for &view in views {
        if opaque_mentions(world, views, view, (0, view.text.len()), &[&target.name]) {
            return None;
        }
        let spans = selected_spans(
            view.analysis
                .occurrences
                .iter()
                .filter(|occ| global_reference(occ, &target.name)),
        )?;
        if spans.is_empty() {
            continue;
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
        }
        edits.push((view, spans));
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
    let view = world.view(uri)?;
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
    let views = world.views();
    let edits = if let Some(id) = target.binder {
        let binder = &view.analysis.binders[id];
        let region = enclosing_form(view.tree, binder.start)?;
        let name = new_name.unwrap_or(&target.name);
        if view.tree.errors() > 0
            || view.analysis.keyword_binders.contains(&id)
            || (binder.space == Space::Value
                && (special(world, &views, &target.name) || special(world, &views, name)))
            || opaque_mentions(world, &views, view, region, &[&target.name, name])
            || symbol_name(name, &view.analysis.shorthands)?.0 != name
            || !can_rename_local_at(view.text, view.tree, view.analysis, target, name)
        {
            return None;
        }
        let spans = selected_spans(view.analysis.related(target))?;
        if new_name.is_some()
            && !checked_replacement(view, &spans, name, |occ| {
                occ.binder == Some(id) && occ.space == target.space && occ.name == name
            })
        {
            return None;
        }
        vec![(view, spans)]
    } else {
        global_edits(world, &views, target, new_name)?
    };
    let Some(name) = new_name else {
        return Some(json!({
            "range": lines.range(target.start, target.end),
            "placeholder": target.surface,
        }));
    };
    Some(output(world, edits, name))
}
