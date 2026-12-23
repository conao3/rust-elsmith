leanfran::lean! {
    pub mod proved;
    r#"
    inductive Param where
      | positional
      | rest
      | key (name : String)
      deriving DecidableEq, Repr

    def keyIndex (name : String) : List Param → Nat → Option Nat
      | [], _ => none
      | .key k :: ps, i => if k = name then some i else keyIndex name ps (i + 1)
      | _ :: ps, i => keyIndex name ps (i + 1)

    def governingKey : List (Option String) → Option String → Option String
      | [], current => current
      | [k], _ => k
      | _ :: _ :: rest, current => governingKey rest current

    def activeFrom (all : List Param) :
        List Param → List (Option String) → Option String → Nat → Option Nat
      | [], _, _, _ => none
      | .positional :: _, [], _, i => some i
      | .positional :: ps, _ :: args, current, i => activeFrom all ps args current (i + 1)
      | .rest :: _, _, _, i => some i
      | .key _ :: _, args, current, _ => (governingKey args current).bind (fun k => keyIndex k all 0)

    def activeParameter (params : List Param) (args : List (Option String))
        (current : Option String) : Option Nat :=
      activeFrom params params args current 0

    theorem positional_slot (all tail : List Param) (args : List (Option String))
        (current : Option String) (n i : Nat) (h : args.length < n) :
        activeFrom all (List.replicate n .positional ++ tail) args current i =
          some (i + args.length) := by
      induction args generalizing n i with
      | nil =>
        cases n with
        | zero => simp at h
        | succ m => simp [List.replicate_succ, activeFrom]
      | cons a rest ih =>
        cases n with
        | zero => simp at h
        | succ m =>
          simp only [List.replicate_succ, List.cons_append, activeFrom]
          rw [ih m (i + 1) (by simp only [List.length_cons] at h; omega)]
          simp; omega

    theorem rest_absorbs (all tail : List Param) (args : List (Option String))
        (current : Option String) (n i : Nat) (h : n ≤ args.length) :
        activeFrom all (List.replicate n .positional ++ .rest :: tail) args current i =
          some (i + n) := by
      induction n generalizing args i with
      | zero => simp [activeFrom]
      | succ m ih =>
        cases args with
        | nil => simp at h
        | cons a rest =>
          simp only [List.replicate_succ, List.cons_append, activeFrom]
          rw [ih rest (i + 1) (by simp only [List.length_cons] at h; omega)]
          congr 1; omega

    theorem beyond_arity (all : List Param) (args : List (Option String))
        (current : Option String) (n i : Nat) (h : n ≤ args.length) :
        activeFrom all (List.replicate n .positional) args current i = none := by
      induction n generalizing args i with
      | zero => simp [activeFrom]
      | succ m ih =>
        cases args with
        | nil => simp at h
        | cons a rest =>
          simp only [List.replicate_succ, activeFrom]
          exact ih rest (i + 1) (by simp only [List.length_cons] at h; omega)

    theorem keys_follow_positionals (all tail : List Param) (pre rest : List (Option String))
        (current : Option String) (name : String) (i : Nat) :
        activeFrom all (List.replicate pre.length .positional ++ .key name :: tail)
            (pre ++ rest) current i =
          (governingKey rest current).bind (fun k => keyIndex k all 0) := by
      induction pre generalizing i with
      | nil => simp [activeFrom]
      | cons a pre ih =>
        simp only [List.length_cons, List.replicate_succ, List.cons_append, activeFrom]
        exact ih (i + 1)

    theorem governing_value (pairs : List (Option String × Option String)) (k current : Option String) :
        governingKey (pairs.flatMap (fun p => [p.1, p.2]) ++ [k]) current = k := by
      induction pairs with
      | nil => simp [governingKey]
      | cons p rest ih => simpa [governingKey] using ih

    theorem governing_keyword (pairs : List (Option String × Option String)) (current : Option String) :
        governingKey (pairs.flatMap (fun p => [p.1, p.2])) current = current := by
      induction pairs with
      | nil => simp [governingKey]
      | cons p rest ih => simpa [governingKey] using ih

    theorem key_found (name : String) (pre post : List Param) (i : Nat)
        (h : Param.key name ∉ pre) :
        keyIndex name (pre ++ .key name :: post) i = some (i + pre.length) := by
      induction pre generalizing i with
      | nil => simp [keyIndex]
      | cons p rest ih =>
        have hp : p ≠ .key name := fun e => h (by simp [e])
        have hr : Param.key name ∉ rest := fun m => h (by simp [m])
        cases p with
        | key k =>
          have hk : k ≠ name := fun e => hp (by rw [e])
          simp only [List.cons_append, keyIndex, hk, ite_false]
          rw [ih (i + 1) hr]; simp; omega
        | positional =>
          simp only [List.cons_append, keyIndex]
          rw [ih (i + 1) hr]; simp; omega
        | rest =>
          simp only [List.cons_append, keyIndex]
          rw [ih (i + 1) hr]; simp; omega

    theorem key_missing (name : String) (ps : List Param) (i : Nat)
        (h : Param.key name ∉ ps) : keyIndex name ps i = none := by
      induction ps generalizing i with
      | nil => simp [keyIndex]
      | cons p rest ih =>
        have hr : Param.key name ∉ rest := fun m => h (by simp [m])
        cases p with
        | key k =>
          have hk : k ≠ name := fun e => h (by simp [e])
          simp only [keyIndex, hk, ite_false]
          exact ih (i + 1) hr
        | positional => exact ih (i + 1) hr
        | rest => exact ih (i + 1) hr

    theorem active_positional (tail : List Param) (args : List (Option String))
        (current : Option String) (n : Nat) (h : args.length < n) :
        activeParameter (List.replicate n .positional ++ tail) args current = some args.length := by
      unfold activeParameter
      rw [positional_slot _ tail args current n 0 h]
      simp

    theorem active_rest (tail : List Param) (args : List (Option String))
        (current : Option String) (n : Nat) (h : n ≤ args.length) :
        activeParameter (List.replicate n .positional ++ .rest :: tail) args current = some n := by
      unfold activeParameter
      rw [rest_absorbs _ tail args current n 0 h]
      simp

    theorem active_beyond_arity (args : List (Option String)) (current : Option String) (n : Nat)
        (h : n ≤ args.length) :
        activeParameter (List.replicate n .positional) args current = none :=
      beyond_arity _ args current n 0 h

    theorem active_examples :
        activeParameter [.positional, .positional, .rest] [none, none, none, none] none = some 2 ∧
        activeParameter [.positional, .key ":test", .key ":key"] [none] (some ":key") = some 2 ∧
        activeParameter [.positional, .key ":test", .key ":key"] [none, some ":test"] none = some 1 ∧
        activeParameter [.positional, .key ":test", .key ":key"] [none, some ":test", none] none = none ∧
        activeParameter [.positional, .key ":test"] [none, some ":nope"] none = none ∧
        activeParameter [.positional, .positional] [none, none] none = none := by
      decide
    "#
}

pub use proved::Param;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameter {
    pub label: String,
    pub start: usize,
    pub end: usize,
    pub param: Param,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub label: String,
    pub name: String,
    pub parameters: Vec<Parameter>,
}

fn tokens(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_whitespace() {
            at += 1;
            continue;
        }
        let start = at;
        let mut depth = 0i32;
        let mut in_string = false;
        while at < bytes.len() {
            match bytes[at] {
                b'\\' => {
                    at += 1;
                    if let Some(ch) = text[at..].chars().next() {
                        at += ch.len_utf8();
                    }
                    continue;
                }
                b'?' if !in_string
                    && (at == start
                        || bytes[at - 1].is_ascii_whitespace()
                        || matches!(bytes[at - 1], b'(' | b'[' | b'\'' | b'`' | b',')) =>
                {
                    at += 1;
                    if bytes.get(at) == Some(&b'\\') {
                        at += 1;
                    }
                    if let Some(ch) = text[at..].chars().next() {
                        at += ch.len_utf8();
                    }
                    continue;
                }
                b'"' => in_string = !in_string,
                b'(' | b'[' if !in_string => depth += 1,
                b')' | b']' if !in_string => {
                    depth -= 1;
                    if depth < 0 {
                        break;
                    }
                }
                byte if !in_string && byte.is_ascii_whitespace() && depth == 0 => break,
                _ => {}
            }
            at += 1;
        }
        if at == start {
            at += 1;
            continue;
        }
        out.push((start, at));
    }
    out
}

fn key_name(token: &str) -> String {
    let inner = token.trim_start_matches(['(', '[']);
    let first = inner
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .find(|part| !part.is_empty())
        .unwrap_or_default();
    let name = first.trim_start_matches(':').to_lowercase();
    format!(":{name}")
}

pub fn parse_usage(usage: &str) -> Option<Signature> {
    let trimmed = usage.trim();
    let body_start = trimmed.find('(')? + 1;
    let body_end = trimmed.rfind(')')?;
    if body_end < body_start {
        return None;
    }
    let body = &trimmed[body_start..body_end];
    let items = tokens(body);
    let (name_start, name_end) = *items.first()?;
    let name = body[name_start..name_end].to_owned();
    let mut parameters = Vec::new();
    let mut mode = "";
    for &(start, end) in &items[1..] {
        let token = &body[start..end];
        if token.starts_with('&') {
            mode = match token {
                "&rest" | "&body" => "&rest",
                "&key" => "&key",
                "&optional" => "&optional",
                _ => "&skip",
            };
            continue;
        }
        if mode == "&skip" {
            continue;
        }
        let param = if mode == "&rest" || token.ends_with("...") {
            Param::Rest
        } else if mode == "&key" {
            Param::Key {
                name: key_name(token),
            }
        } else {
            Param::Positional
        };
        parameters.push(Parameter {
            label: token.to_owned(),
            start: body_start + start,
            end: body_start + end,
            param,
        });
    }
    Some(Signature {
        label: trimmed.to_owned(),
        name,
        parameters,
    })
}

pub fn active_parameter(
    signature: &Signature,
    args: &[Option<String>],
    current: Option<String>,
) -> Option<usize> {
    let params: Vec<Param> = signature
        .parameters
        .iter()
        .map(|parameter| parameter.param.clone())
        .collect();
    proved::active_parameter(params, args.to_vec(), current)
        .and_then(|index| u64::try_from(index).ok())
        .and_then(|index| usize::try_from(index).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kw(name: &str) -> Option<String> {
        Some(name.to_owned())
    }

    #[test]
    fn parses_usage_strings() {
        let signature = parse_usage("(cl-remove-if PREDICATE SEQ [KEYWORD VALUE]...)").unwrap();
        assert_eq!(signature.name, "cl-remove-if");
        let kinds: Vec<_> = signature
            .parameters
            .iter()
            .map(|parameter| parameter.param.clone())
            .collect();
        assert_eq!(
            kinds,
            vec![Param::Positional, Param::Positional, Param::Rest]
        );
        let label = &signature.label;
        let last = &signature.parameters[2];
        assert_eq!(&label[last.start..last.end], "[KEYWORD VALUE]...");
        let keys = parse_usage("(demo A &optional B &key TEST (KEY 1) ((:other O)))").unwrap();
        let kinds: Vec<_> = keys
            .parameters
            .iter()
            .map(|parameter| parameter.param.clone())
            .collect();
        assert_eq!(
            kinds,
            vec![
                Param::Positional,
                Param::Positional,
                Param::Key {
                    name: ":test".to_owned()
                },
                Param::Key {
                    name: ":key".to_owned()
                },
                Param::Key {
                    name: ":other".to_owned()
                },
            ]
        );
    }

    #[test]
    fn computes_active_parameters() {
        let signature = parse_usage("(f A &optional B &rest C)").unwrap();
        assert_eq!(active_parameter(&signature, &[], None), Some(0));
        assert_eq!(active_parameter(&signature, &[None], None), Some(1));
        assert_eq!(
            active_parameter(&signature, &[None, None, None, None], None),
            Some(2)
        );
        let fixed = parse_usage("(g A B)").unwrap();
        assert_eq!(active_parameter(&fixed, &[None, None], None), None);
        let keys = parse_usage("(h A &key TEST KEY)").unwrap();
        assert_eq!(active_parameter(&keys, &[None], kw(":key")), Some(2));
        assert_eq!(active_parameter(&keys, &[None, kw(":test")], None), Some(1));
        assert_eq!(
            active_parameter(&keys, &[None, kw(":test"), None], None),
            None
        );
        assert_eq!(
            active_parameter(&keys, &[None, kw(":test"), None, kw(":key")], None),
            Some(2)
        );
        assert_eq!(active_parameter(&keys, &[None, kw(":nope")], None), None);
    }

    #[test]
    fn tokens_ignore_delimiters_and_spaces_in_strings_and_char_literals() {
        let with_strings =
            parse_usage("(fmt A &optional (PREFIX \" (\") (SUFFIX \") \") B)").unwrap();
        assert_eq!(with_strings.parameters.len(), 4);
        assert_eq!(with_strings.parameters[1].label, "(PREFIX \" (\")");
        assert_eq!(with_strings.parameters[2].label, "(SUFFIX \") \")");
        assert_eq!(with_strings.parameters[3].label, "B");

        let with_chars = parse_usage(
            "(pair PRED? &optional (OPEN ?\\() (CLOSE ?\\)) (SEP ?\\ ) (QUOTE ?\") TAIL)",
        )
        .unwrap();
        assert_eq!(with_chars.parameters.len(), 6);
        assert_eq!(with_chars.parameters[0].label, "PRED?");
        assert_eq!(with_chars.parameters[1].label, "(OPEN ?\\()");
        assert_eq!(with_chars.parameters[2].label, "(CLOSE ?\\))");
        assert_eq!(with_chars.parameters[3].label, "(SEP ?\\ )");
        assert_eq!(with_chars.parameters[4].label, "(QUOTE ?\")");
        assert_eq!(with_chars.parameters[5].label, "TAIL");
    }
}
