use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::analysis::{OccurrenceIndex, Role, Space, can_rename_locals, forms};
use crate::convention;
use crate::elisp_header::{Cookie, lexical_cookie};
use crate::intel::{View, World};
use crate::navigation::Lines;
use crate::project::DiagnosticFilter;
use crate::signature::{Param, parse_usage};
use crate::syntax::{Kind, Node};

#[derive(PartialEq)]
pub(crate) struct Action {
    pub title: String,
    pub kind: &'static str,
    pub edit: Value,
}

#[derive(PartialEq)]
pub(crate) struct Diagnostic {
    pub value: Value,
    pub action: Option<Action>,
}

fn warning(lines: &Lines<'_>, range: (usize, usize), code: &str, message: String) -> Diagnostic {
    Diagnostic {
        value: json!({
            "range": lines.range(range.0, range.1),
            "severity": 2,
            "source": "elsmith",
            "code": code,
            "message": message
        }),
        action: None,
    }
}

const MAX_SYNTAX_DIAGNOSTICS: usize = 100;

fn syntax(node: &Node, start: usize, lines: &Lines<'_>, out: &mut Vec<Diagnostic>) {
    if out.len() >= MAX_SYNTAX_DIAGNOSTICS {
        return;
    }
    if node.error {
        let end = if node.is_token() {
            start + node.len
        } else {
            start
        };
        let mut diagnostic = warning(lines, (start, end), "syntax", "Invalid Lisp syntax".into());
        diagnostic.value["severity"] = json!(1);
        out.push(diagnostic);
        if out.len() >= MAX_SYNTAX_DIAGNOSTICS {
            return;
        }
    }
    let mut offset = start;
    for child in &node.children {
        if out.len() >= MAX_SYNTAX_DIAGNOSTICS {
            break;
        }
        syntax(child, offset, lines, out);
        offset += child.len;
    }
}

fn footer_cookie(view: View<'_>, lines: &Lines<'_>) -> (bool, Option<Diagnostic>) {
    if lexical_cookie(view.text).cookie != Cookie::Unspecified {
        return (false, None);
    }
    let mut footer = None;
    let mut cursor = 0;
    for node in &view.tree.root.children {
        let start = cursor;
        cursor += node.len;
        if node.kind != Kind::Comment {
            if !node.kind.is_trivia() {
                footer = None;
            }
            continue;
        }
        let begin = view.text[..start].rfind('\n').map_or(0, |lf| lf + 1);
        if !view.text[begin..start].trim().is_empty() {
            footer = None;
            continue;
        }
        let comment = view.text[start..cursor].trim_start_matches(';').trim();
        if comment == "Local Variables:" {
            footer = Some(None);
        } else if let Some(cookie) = &mut footer {
            if comment == "End:" {
                if let Some((begin, end, value)) = cookie.take() {
                    let mut diagnostic = warning(
                        lines,
                        (begin, end),
                        "footer-lexical-binding",
                        "Emacs reads lexical-binding from the file header".into(),
                    );
                    diagnostic.action = Some(Action {
                        title: "Move lexical-binding to the header".into(),
                        kind: "refactor.rewrite",
                        edit: json!([
                            header_edit(view.text, lines, value),
                            {"range": lines.range(begin, end), "newText": ""}
                        ]),
                    });
                    return (true, Some(diagnostic));
                }
                footer = None;
            } else if let Some(value @ ("t" | "nil")) =
                comment.strip_prefix("lexical-binding:").map(str::trim)
            {
                let end = cursor + usize::from(view.text.as_bytes().get(cursor) == Some(&b'\n'));
                *cookie = Some((begin, end, value));
            }
        }
    }
    (true, None)
}

fn header_edit(text: &str, lines: &Lines<'_>, value: &str) -> Value {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let (offset, prefix) = if text.starts_with("#!") {
        match text.find('\n') {
            Some(end) => (end + 1, ""),
            None => (text.len(), newline),
        }
    } else {
        (0, "")
    };
    let first_line = text[offset..]
        .split(['\r', '\n'])
        .next()
        .unwrap_or_default();
    if first_line.starts_with(';') {
        if let Some((first, after)) = first_line.split_once("-*-")
            && let Some((cookie, _)) = after.split_once("-*-")
        {
            let start = offset + first.len() + 3;
            let cookie = cookie.trim().trim_end_matches(';');
            let new_text = if cookie.is_empty() {
                format!(" lexical-binding: {value}; ")
            } else if cookie.contains(':') {
                format!(" {cookie}; lexical-binding: {value}; ")
            } else {
                format!(" mode: {cookie}; lexical-binding: {value}; ")
            };
            return json!({"range": lines.range(start, start + after.find("-*-").unwrap_or_default()), "newText": new_text});
        }
        if first_line.starts_with(";;;") && first_line.contains(" --- ") {
            let end = offset + first_line.trim_end().len();
            return json!({"range": lines.range(end, end), "newText": format!(" -*- lexical-binding: {value}; -*-")});
        }
    }
    json!({
        "range": lines.range(offset, offset),
        "newText": format!("{prefix};;; -*- lexical-binding: {value}; -*-{newline}")
    })
}

pub(crate) fn collect_with_filter<'a>(
    world: &World<'a>,
    view: View<'a>,
    filter: &DiagnosticFilter,
) -> (Vec<Diagnostic>, Option<Action>) {
    let lines = Lines::new(view.text, world.encoding);
    let mut out = Vec::new();
    syntax(&view.tree.root, 0, &lines, &mut out);
    let syntax_valid = out.is_empty();
    let (no_header, footer) = footer_cookie(view, &lines);
    let header = (no_header && footer.is_none()).then(|| Action {
        title: "Add a lexical-binding header".into(),
        kind: "refactor.rewrite",
        edit: json!([header_edit(view.text, &lines, "t")]),
    });
    let footer_found = footer.is_some();
    out.extend(footer);
    let references: HashSet<_> = view
        .analysis
        .occurrences
        .iter()
        .filter(|site| site.role != Role::Binding)
        .filter_map(|site| site.binder)
        .collect();
    let index = OccurrenceIndex::new(view.analysis);
    let open_views = world.open_views();
    let open_paths = world.open_paths();
    let mut libraries = None;
    if syntax_valid {
        let mut top_spans = Vec::new();
        let mut cursor = 0;
        for node in &view.tree.root.children {
            let end = cursor + node.len;
            if !node.kind.is_trivia() {
                top_spans.push((cursor, end));
            }
            cursor = end;
        }
        let mut top_uncertain = vec![false; top_spans.len()];
        let mut loose_uncertain = false;
        for site in &view.analysis.occurrences {
            if !site.certain {
                let idx = top_spans.partition_point(|&(_, end)| end <= site.start);
                if top_spans
                    .get(idx)
                    .is_some_and(|&(start, end)| start <= site.start && site.start < end)
                {
                    top_uncertain[idx] = true;
                } else {
                    loose_uncertain = true;
                }
            }
        }
        if !loose_uncertain {
            let mut renames = Vec::new();
            for binder in &view.analysis.binders {
                let idx = top_spans.partition_point(|&(_, end)| end <= binder.start);
                if top_spans.get(idx).is_none_or(|&(start, end)| {
                    binder.start < start || binder.start >= end || top_uncertain[idx]
                }) {
                    continue;
                }
                if binder.space != Space::Value
                    || binder.dynamic
                    || binder.name.starts_with('_')
                    || references.contains(&binder.id)
                    || world.is_special_variable(
                        view,
                        &binder.name,
                        &open_views,
                        &open_paths,
                        &mut libraries,
                    )
                {
                    continue;
                }
                out.push(warning(
                    &lines,
                    (binder.start, binder.end),
                    "unused-local",
                    format!("Unused local variable `{}`", binder.name),
                ));
                let replacement = format!("_{}", binder.name);
                if view.text.get(binder.start..binder.end) == Some(binder.name.as_str())
                    && view.analysis.shorthands.is_empty()
                    && !world.is_special_variable(
                        view,
                        &replacement,
                        &open_views,
                        &open_paths,
                        &mut libraries,
                    )
                    && let Some(target) = index.at(binder.start)
                {
                    renames.push((out.len() - 1, binder, target, replacement));
                }
            }
            let targets: Vec<_> = renames
                .iter()
                .map(|(_, _, target, replacement)| (*target, replacement.as_str()))
                .collect();
            let accepted = can_rename_locals(view.text, view.tree, view.analysis, &targets);
            for ((item, binder, _, replacement), _) in renames
                .iter()
                .zip(accepted)
                .filter(|(_, accepted)| *accepted)
            {
                out[*item].action = Some(Action {
                    title: format!("Rename `{}` to `{replacement}`", binder.name),
                    kind: "quickfix",
                    edit: json!([{
                        "range": lines.range(binder.start, binder.end),
                        "newText": replacement,
                    }]),
                });
            }
        }
    }

    let imports: HashSet<_> = view
        .analysis
        .imports
        .iter()
        .filter_map(|import| import.feature.as_deref())
        .collect();
    let mut symbols = HashMap::new();
    for occurrence in &view.analysis.occurrences {
        if !occurrence.certain
            || occurrence.binder.is_some()
            || occurrence.role != Role::Reference
            || !matches!(occurrence.space, Space::Value | Space::Function)
            || matches!(occurrence.name.as_str(), "nil" | "t")
            || occurrence.name.starts_with(':')
        {
            continue;
        }
        let name = occurrence.name.as_str();
        let space = occurrence.space;
        let (info, require) = symbols.entry((name, space)).or_insert_with(|| {
            let info = world.diagnostic_symbol(
                view,
                name,
                space,
                &open_views,
                &open_paths,
                &mut libraries,
            );
            let require = info
                .as_ref()
                .and_then(|info| info.feature)
                .filter(|feature| {
                    syntax_valid
                        && !imports.contains(feature)
                        && world.unique_feature(
                            view,
                            name,
                            space,
                            feature,
                            &open_views,
                            &open_paths,
                        )
                })
                .and_then(|feature| {
                    world
                        .require_edit(view, feature)
                        .map(|edit| (feature, edit))
                });
            (info, require)
        });
        let range = (occurrence.start, occurrence.end);
        if info.is_some() {
            if let Some((feature, edit)) = require {
                let mut item = warning(
                    &lines,
                    range,
                    "missing-require",
                    format!("`{name}` comes from feature `{feature}`"),
                );
                item.action = Some(Action {
                    title: format!("Require `{feature}`"),
                    kind: "quickfix",
                    edit: json!([edit]),
                });
                out.push(item);
            }
        } else if world.catalog.is_some()
            && !view
                .analysis
                .definitions
                .iter()
                .any(|definition| definition.name == name && definition.space == space)
        {
            let cell = if space == Space::Value {
                "variable"
            } else {
                "function"
            };
            out.push(warning(
                &lines,
                range,
                "unbound-symbol",
                format!("Unknown {cell} `{name}`"),
            ));
        }
    }
    let all = forms(view.tree);
    let mut calls = Vec::new();
    World::calls(&all, &mut calls);
    let mut arities = HashMap::new();
    for items in calls {
        let range = items[0].range();
        let Some(site) = index.at(range.0).filter(|site| {
            site.start == range.0
                && site.space == Space::Function
                && site.role == Role::Reference
                && site.binder.is_none()
                && site.certain
        }) else {
            continue;
        };
        let Some(bounds) = arities.entry(site.name.as_str()).or_insert_with(|| {
            let info = symbols
                .get(&(site.name.as_str(), Space::Function))?
                .0
                .as_ref()?;
            arity(info.usage.as_deref()?)
        }) else {
            continue;
        };
        let actual = items.len() - 1;
        if actual < bounds.0 || bounds.1.is_some_and(|max| actual > max) {
            let expected = match bounds.1 {
                Some(max) if max == bounds.0 => max.to_string(),
                Some(max) => format!("{} to {max}", bounds.0),
                None => format!("at least {}", bounds.0),
            };
            out.push(warning(
                &lines,
                range,
                "arity",
                format!("`{}` takes {expected} arguments, got {actual}", site.name),
            ));
        }
    }
    if !filter.is_disabled("emacs-version-requirement") {
        for finding in crate::emacs_version::check_with(view, &all, |name, space| {
            world.has_defined_symbol(view, name, space, &open_views, &open_paths)
        }) {
            out.push(warning(
                &lines,
                (finding.start, finding.end),
                "emacs-version-requirement",
                finding.message,
            ));
        }
    }
    for finding in convention::check(
        world.workspace,
        view,
        &index,
        &all,
        syntax_valid,
        footer_found,
        filter,
    ) {
        out.push(warning(
            &lines,
            (finding.start, finding.end),
            finding.code,
            finding.message,
        ));
    }
    out.retain(|item| {
        item.value["code"]
            .as_str()
            .is_none_or(|code| !filter.is_disabled(code))
    });
    out.sort_by_key(|item| {
        let start = &item.value["range"]["start"];
        (start["line"].as_u64(), start["character"].as_u64())
    });
    (out, header)
}

/// The convention findings that replace package-lint's.
pub(crate) fn conventions(
    world: &World<'_>,
    view: View<'_>,
    filter: &DiagnosticFilter,
) -> Vec<convention::Finding> {
    let index = OccurrenceIndex::new(view.analysis);
    convention::check(
        world.workspace,
        view,
        &index,
        &forms(view.tree),
        view.tree.errors() == 0,
        false,
        filter,
    )
}

fn arity(usage: &str) -> Option<(usize, Option<usize>)> {
    let signature = parse_usage(usage)?;
    let mut minimum = 0;
    let mut maximum = Some(0);
    for parameter in &signature.parameters {
        let prefix = &signature.label[..parameter.start];
        let optional = prefix
            .split_ascii_whitespace()
            .any(|token| token == "&optional")
            || parameter.label.starts_with('[');
        if matches!(parameter.param, Param::Rest | Param::Key { .. }) {
            if parameter.label.ends_with("...") && !optional {
                minimum += 1;
            }
            maximum = None;
            break;
        }
        if !optional {
            minimum += 1;
        }
        if let Some(maximum) = &mut maximum {
            *maximum += 1;
        }
    }
    Some((minimum, maximum))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elisp_header::{Cookie, lexical_cookie};
    use crate::position::Encoding;

    #[test]
    fn header_edit_inserts_column_zero_header_before_indented_comments() {
        for sample in [
            " ;; -*- mode: emacs-lisp -*-\n(defun demo () 1)\n",
            " ;;; demo.el --- Summary\n(defun demo () 1)\n",
        ] {
            assert_eq!(lexical_cookie(sample).cookie, Cookie::Unspecified);
            let lines = Lines::new(sample, Encoding::Utf16);
            let edit = header_edit(sample, &lines, "t");
            assert_eq!(
                edit["range"],
                json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}})
            );
            let updated = format!("{}{sample}", edit["newText"].as_str().unwrap());
            assert_eq!(lexical_cookie(&updated).cookie, Cookie::Lexical);
        }
    }
}
