//! Spring mapping annotations decoded from Java source text: no compiler, no
//! classpath, no AST. The lexer keeps just enough of the language to find
//! annotations and read their string arguments.
//!
//! The rule that matters for the caller: an unresolved piece of the path (a
//! constant declared outside this file, for example) is left out and the
//! literals on both sides are joined, so the rest of the path stays searchable.
//! `ExternalPaths.CONTEXT_PATH + "/api/..."` yields `/api/...`, while
//! `"/a" + UNKNOWN + "/b"` yields `/a/b`.

use std::borrow::Cow;
use std::collections::BTreeMap;

/// One endpoint a controller method answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    /// Every HTTP method the mapping answers, uppercased. Empty means the
    /// mapping names no method, so it answers every method.
    pub methods: Vec<String>,
    /// Mapping path as written, `{var}` segments included.
    pub path: String,
    /// `Controller.method`.
    pub handler: String,
    /// Zero-based line of the mapping annotation.
    pub line: u32,
    /// Zero-based column of the `@`, counted in chars (the host counts UTF-16
    /// code units; they differ only on lines with astral characters).
    pub col: u32,
    /// Interface that supplied an inherited method mapping, when this route is
    /// the implementing class's row rather than the interface's own row.
    pub source: Option<String>,
}

/// Whether a Java type declaration is a class or an interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TypeKind {
    #[default]
    Class,
    Interface,
}

/// One method's mapping annotation, already decoded into verbs and paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MethodMapping {
    /// HTTP methods, uppercased. Empty means any method.
    pub methods: Vec<String>,
    /// Method-level paths, with the class prefix not yet applied.
    pub paths: Vec<String>,
    /// Position of the mapping annotation.
    pub line: u32,
    pub col: u32,
}

/// One method declaration in a type. `mapping` is `None` for a method without
/// a mapping annotation, including an implementation of an interface method.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MethodInfo {
    pub name: String,
    /// Parameter types, simple names only, in declaration order.
    pub parameters: Vec<String>,
    pub mapping: Option<MethodMapping>,
    /// Position of the method name.
    pub line: u32,
    pub col: u32,
}

/// What one Java type declaration says about mappings and inheritance.
#[derive(Clone, Debug, Default)]
pub struct ClassInfo {
    /// Simple type name as declared.
    pub name: String,
    pub kind: TypeKind,
    /// Class-level mapping paths, or `None` when the type declares no mapping.
    /// A bare `@RequestMapping` yields `Some([""])`.
    pub mappings: Option<Vec<String>>,
    /// Type names in the `extends` and `implements` clauses, in source order.
    pub parents: Vec<String>,
    /// Methods declared directly by this type, in source order.
    pub methods: Vec<MethodInfo>,
}

struct Ann<'a> {
    name: String,
    args: Vec<Token<'a>>,
    line: u32,
    col: u32,
    start: usize,
    end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Identifier or keyword.
    Word,
    /// String literal, value already unescaped.
    Text,
    Punct,
}

#[derive(Clone, Debug)]
struct Token<'a> {
    kind: Kind,
    text: Cow<'a, str>,
    line: u32,
    col: u32,
}

/// Unescape the body of a Java string literal, matching the lexer's previous
/// per-character handling: a known escape becomes its character, an unknown one
/// drops the backslash, and a trailing backslash stays.
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn tokenize(text: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    let mut line = 0u32;
    let mut col = 0u32;
    while let Some((i, c)) = chars.next() {
        if c == '\n' {
            line += 1;
            col = 0;
            continue;
        }
        if c.is_whitespace() {
            col += 1;
            continue;
        }
        if c == '/' && matches!(chars.peek(), Some(&(_, '/'))) {
            col += 1;
            while let Some(&(_, ch)) = chars.peek() {
                if ch == '\n' {
                    break;
                }
                chars.next();
                col += 1;
            }
            continue;
        }
        if c == '/' && matches!(chars.peek(), Some(&(_, '*'))) {
            chars.next();
            col += 2;
            while let Some((_, ch)) = chars.next() {
                if ch == '*' && matches!(chars.peek(), Some(&(_, '/'))) {
                    chars.next();
                    break;
                }
                if ch == '\n' {
                    line += 1;
                    col = 0;
                } else {
                    col += 1;
                }
            }
            continue;
        }
        if c == '"' {
            let (start_line, start_col) = (line, col);
            let content_start = i + 1;
            let mut content_end = text.len();
            let mut escaped = false;
            col += 1;
            while let Some((j, ch)) = chars.next() {
                if ch == '"' {
                    content_end = j;
                    col += 1;
                    break;
                }
                if ch == '\\' {
                    escaped = true;
                    if chars.next().is_some() {
                        col += 2;
                    } else {
                        col += 1;
                    }
                } else if ch == '\n' {
                    line += 1;
                    col = 0;
                } else {
                    col += 1;
                }
            }
            let raw = &text[content_start..content_end];
            let value = if escaped { Cow::Owned(unescape(raw)) } else { Cow::Borrowed(raw) };
            out.push(Token {
                kind: Kind::Text,
                text: value,
                line: start_line,
                col: start_col,
            });
            continue;
        }
        if c == '\'' {
            col += 1;
            while let Some((_, ch)) = chars.next() {
                if ch == '\'' {
                    col += 1;
                    break;
                }
                if ch == '\\' {
                    if chars.next().is_some() {
                        col += 2;
                    } else {
                        col += 1;
                    }
                } else if ch == '\n' {
                    line += 1;
                    col = 0;
                } else {
                    col += 1;
                }
            }
            continue;
        }
        if c.is_alphanumeric() || c == '_' || c == '$' {
            let (start_line, start_col) = (line, col);
            let start = i;
            col += 1;
            while let Some(&(_, ch)) = chars.peek() {
                if ch.is_alphanumeric() || ch == '_' || ch == '$' {
                    chars.next();
                    col += 1;
                } else {
                    break;
                }
            }
            let end = chars.peek().map(|&(at, _)| at).unwrap_or(text.len());
            out.push(Token {
                kind: Kind::Word,
                text: Cow::Borrowed(&text[start..end]),
                line: start_line,
                col: start_col,
            });
            continue;
        }
        out.push(Token {
            kind: Kind::Punct,
            text: Cow::Borrowed(&text[i..i + c.len_utf8()]),
            line,
            col,
        });
        col += 1;
    }
    out
}

/// Brace depth in front of every token.
fn depths(tokens: &[Token<'_>]) -> Vec<i32> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut depth = 0i32;
    for token in tokens {
        out.push(depth);
        if token.kind == Kind::Punct {
            match token.text.as_ref() {
                "{" => depth += 1,
                "}" => depth -= 1,
                _ => {}
            }
        }
    }
    out
}

/// Read `@Name(args)` starting at the `@` token; returns the annotation and the
/// index after it. The name may be fully qualified; only its last segment is
/// kept, so `@org.springframework.web.bind.annotation.PostMapping` is a mapping.
fn read_annotation<'a>(tokens: &[Token<'a>], at: usize) -> Option<(Ann<'a>, usize)> {
    let first = tokens.get(at + 1)?;
    if first.kind != Kind::Word {
        return None;
    }
    let mut name = first.text.rsplit('.').next().unwrap_or("").to_owned();
    let mut next = at + 2;
    while next + 1 < tokens.len()
        && tokens[next].kind == Kind::Punct
        && tokens[next].text == "."
        && tokens[next + 1].kind == Kind::Word
    {
        name = tokens[next + 1].text.rsplit('.').next().unwrap_or("").to_owned();
        next += 2;
    }
    let mut args = Vec::new();
    let opens = tokens
        .get(next)
        .map(|token| token.kind == Kind::Punct && token.text == "(")
        .unwrap_or(false);
    if opens {
        next += 1;
        let mut depth = 1i32;
        while next < tokens.len() {
            let token = &tokens[next];
            if token.kind == Kind::Punct {
                match token.text.as_ref() {
                    "(" => depth += 1,
                    ")" => {
                        depth -= 1;
                        if depth == 0 {
                            next += 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if depth > 0 {
                args.push(token.clone());
            }
            next += 1;
        }
    }
    let ann = Ann {
        name,
        args,
        line: tokens[at].line,
        col: tokens[at].col,
        start: at,
        end: next,
    };
    Some((ann, next))
}

/// HTTP method of a mapping annotation; `""` for a bare `@RequestMapping`.
fn verb(name: &str) -> Option<&'static str> {
    match name {
        "GetMapping" => Some("GET"),
        "PostMapping" => Some("POST"),
        "PutMapping" => Some("PUT"),
        "DeleteMapping" => Some("DELETE"),
        "PatchMapping" => Some("PATCH"),
        "RequestMapping" => Some(""),
        _ => None,
    }
}

/// Split on a delimiter that is not inside `()`, `{}` or `[]`.
fn split<'a>(args: &[Token<'a>], delimiter: &str) -> Vec<Vec<Token<'a>>> {
    let mut parts = Vec::new();
    let mut current = Vec::new();
    let mut depth = 0i32;
    for token in args {
        if token.kind == Kind::Punct {
            match token.text.as_ref() {
                "(" | "{" | "[" => depth += 1,
                ")" | "}" | "]" => depth -= 1,
                _ => {}
            }
            if depth == 0 && token.text == delimiter {
                parts.push(std::mem::take(&mut current));
                continue;
            }
        }
        current.push(token.clone());
    }
    parts.push(current);
    parts
}

fn is_brace(token: &Token<'_>) -> bool {
    token.kind == Kind::Punct && (token.text == "{" || token.text == "[")
}

/// The path expression of a mapping annotation: `value = ...`, `path = ...`, or
/// the first positional argument. An array yields one path per element; an
/// annotation with no expression yields one empty path.
fn paths_of<F>(args: &[Token<'_>], consts: &BTreeMap<String, String>, resolve: &mut F) -> Vec<String>
where
    F: FnMut(&str) -> Option<String>,
{
    let parts = split(args, ",");
    let mut named: Option<&[Token<'_>]> = None;
    let mut positional: Option<&[Token<'_>]> = None;
    for part in &parts {
        let is_named =
            part.len() >= 2 && part[0].kind == Kind::Word && part[1].kind == Kind::Punct && part[1].text == "=";
        if is_named {
            if part[0].text == "value" || part[0].text == "path" {
                named = Some(&part[2..]);
            }
        } else if positional.is_none() {
            positional = Some(part.as_slice());
        }
    }
    let expr = named.or(positional).unwrap_or(&[]);
    if expr.is_empty() {
        return vec![String::new()];
    }
    if is_brace(&expr[0]) && expr.len() >= 2 {
        let inner = expr[1..expr.len() - 1].to_vec();
        let paths: Vec<String> = split(&inner, ",")
            .into_iter()
            .filter(|alternative| !alternative.is_empty())
            .map(|alternative| evaluate(&alternative, consts, resolve))
            .collect();
        return if paths.is_empty() { vec![String::new()] } else { paths };
    }
    vec![evaluate(expr, consts, resolve)]
}

/// Concatenate the parts of a `+` expression, skipping the parts that cannot be
/// resolved in this file.
fn evaluate<F>(expr: &[Token<'_>], consts: &BTreeMap<String, String>, resolve: &mut F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let mut out = String::new();
    for piece in split(expr, "+") {
        if let Some(value) = piece_value(&piece, consts, resolve) {
            out.push_str(&value);
        }
    }
    out
}

fn piece_value<F>(piece: &[Token<'_>], consts: &BTreeMap<String, String>, resolve: &mut F) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    if piece.is_empty() {
        return None;
    }
    if piece.len() == 1 && piece[0].kind == Kind::Text {
        return Some(piece[0].text.to_string());
    }
    let qualified = piece.len() % 2 == 1
        && piece.iter().enumerate().all(|(index, token)| {
            if index % 2 == 0 {
                token.kind == Kind::Word
            } else {
                token.kind == Kind::Punct && token.text == "."
            }
        });
    if qualified {
        let name = piece.last()?.text.as_ref();
        if let Some(value) = consts.get(name) {
            return Some(value.clone());
        }
        return resolve(name);
    }
    None
}

/// `static final String NAME = "value";` declarations in this file.
fn constants(tokens: &[Token<'_>]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut i = 0;
    while i + 3 < tokens.len() {
        if tokens[i].kind == Kind::Word
            && tokens[i].text == "String"
            && tokens[i + 1].kind == Kind::Word
            && tokens[i + 2].kind == Kind::Punct
            && tokens[i + 2].text == "="
            && tokens[i + 3].kind == Kind::Text
        {
            map.insert(tokens[i + 1].text.to_string(), tokens[i + 3].text.to_string());
        }
        i += 1;
    }
    map
}

/// The declaration of `String NAME = ...` in this file. `None` means the file
/// does not declare the name; `Some(value)` carries the value when it is a
/// plain string literal, and `Some(None)` when the declaration is not a
/// literal. A non-literal declaration still counts, so a unique but
/// unresolvable declaration cannot borrow another file's value.
pub fn constant_decl(text: &str, name: &str) -> Option<Option<String>> {
    let tokens = tokenize(text);
    let mut declared = false;
    let mut value = None;
    let mut i = 0;
    while i + 2 < tokens.len() {
        if tokens[i].kind == Kind::Word
            && tokens[i].text == "String"
            && tokens[i + 1].kind == Kind::Word
            && tokens[i + 1].text == name
            && tokens[i + 2].kind == Kind::Punct
            && tokens[i + 2].text == "="
        {
            declared = true;
            if tokens.get(i + 3).is_some_and(|token| token.kind == Kind::Text) {
                value = Some(tokens[i + 3].text.to_string());
            }
        }
        i += 1;
    }
    declared.then_some(value)
}

const KEYWORDS: &[&str] = &[
    "if", "for", "while", "switch", "catch", "synchronized", "return", "new", "throw", "this", "super", "assert",
];

/// The name in `... name(...)` that follows an annotation on a method.
fn method_after(tokens: &[Token<'_>], from: usize, body: i32, depth: &[i32]) -> Option<(String, usize)> {
    let mut i = from;
    while i < tokens.len() {
        let token = &tokens[i];
        if token.kind == Kind::Punct && (token.text == ";" || token.text == "{") {
            return None;
        }
        if token.kind == Kind::Punct && token.text == "(" {
            let previous = tokens.get(i.checked_sub(1)?)?;
            if previous.kind == Kind::Word && !KEYWORDS.contains(&previous.text.as_ref()) {
                return Some((previous.text.to_string(), i));
            }
            return None;
        }
        if depth.get(i).copied() != Some(body) {
            return None;
        }
        i += 1;
    }
    None
}

fn annotations_of<'a>(tokens: &[Token<'a>]) -> Vec<Ann<'a>> {
    let mut annotations = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].kind == Kind::Punct
            && tokens[i].text == "@"
            && let Some((ann, next)) = read_annotation(tokens, i)
        {
            annotations.push(ann);
            i = next;
            continue;
        }
        i += 1;
    }
    annotations
}

/// For each annotation, the `class` or `interface` token whose direct body
/// contains it. Keeps several controllers in one file apart: the annotation
/// before a type declaration belongs to the enclosing type, not to the type
/// being declared.
fn owners_of(tokens: &[Token<'_>], annotations: &[Ann<'_>], depth: &[i32]) -> Vec<Option<usize>> {
    let mut owners = Vec::with_capacity(annotations.len());
    let mut open: Vec<(usize, i32)> = Vec::new();
    let mut next = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        let named_type = token.kind == Kind::Word
            && (token.text == "class" || token.text == "interface")
            && !(index > 0
                && tokens[index - 1].kind == Kind::Punct
                && tokens[index - 1].text == ".")
            && tokens.get(index + 1).is_some_and(|next| next.kind == Kind::Word);
        if named_type {
            open.push((index, depth.get(index).copied().unwrap_or(0)));
        }
        if token.kind == Kind::Punct && token.text == "}" {
            while let Some(&(_, level)) = open.last() {
                if depth.get(index).copied() == Some(level + 1) {
                    open.pop();
                } else {
                    break;
                }
            }
        }
        while next < annotations.len() && annotations[next].start == index {
            owners.push(open.last().map(|&(at, _)| at));
            next += 1;
        }
    }
    owners.resize(annotations.len(), None);
    owners
}

/// The class-level mapping annotation before `class_at`, if any. An annotation
/// of an earlier type is separated by a `;` or a `}`.
fn class_mappings<F>(
    tokens: &[Token<'_>],
    annotations: &[Ann<'_>],
    depth: &[i32],
    consts: &BTreeMap<String, String>,
    class_at: usize,
    resolve: &mut F,
) -> Option<Vec<String>>
where
    F: FnMut(&str) -> Option<String>,
{
    let level = depth.get(class_at).copied();
    let mut mapping = None;
    for ann in annotations {
        if ann.end > class_at {
            continue;
        }
        if depth.get(ann.start).copied() != level {
            continue;
        }
        if tokens[ann.end..class_at]
            .iter()
            .any(|token| token.kind == Kind::Punct && (token.text == ";" || token.text == "}"))
        {
            continue;
        }
        if verb(&ann.name).is_some() {
            mapping = Some(paths_of(&ann.args, consts, resolve));
        }
    }
    mapping
}

/// Names in the `extends` and `implements` clauses, in source order. Type
/// arguments (`Base<Foo>`) and bounds (`<T extends Foo>`) are not parents.
fn parents(tokens: &[Token<'_>], class_at: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut angle = 0i32;
    let mut clause = false;
    let mut expect_name = false;
    let mut i = class_at + 2;
    while i < tokens.len() {
        let token = &tokens[i];
        if token.kind == Kind::Punct {
            match token.text.as_ref() {
                "{" if angle == 0 => break,
                "<" => angle += 1,
                ">" => angle -= 1,
                "," if angle == 0 => expect_name = clause,
                _ => {}
            }
        } else if token.kind == Kind::Word && angle == 0 {
            if token.text == "extends" || token.text == "implements" {
                clause = true;
                expect_name = true;
            } else if token.text == "permits" {
                break;
            } else if clause && expect_name {
                out.push(token.text.to_string());
                expect_name = false;
            }
        }
        i += 1;
    }
    out
}


#[derive(Clone, Debug)]
struct TypeDecl {
    at: usize,
    name: String,
    kind: TypeKind,
    body: i32,
    close: usize,
}

fn type_declarations(tokens: &[Token<'_>], depth: &[i32]) -> Vec<TypeDecl> {
    let mut out = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != Kind::Word || (token.text != "class" && token.text != "interface") {
            continue;
        }
        if index > 0
            && tokens[index - 1].kind == Kind::Punct
            && (tokens[index - 1].text == "." || tokens[index - 1].text == "@")
        {
            continue;
        }
        let Some(name) = tokens.get(index + 1) else { continue };
        if name.kind != Kind::Word {
            continue;
        }
        let level = depth.get(index).copied().unwrap_or(0);
        let close = (index + 1..tokens.len())
            .find(|&at| {
                tokens[at].kind == Kind::Punct
                    && tokens[at].text == "}"
                    && depth.get(at).copied() == Some(level + 1)
            })
            .unwrap_or(tokens.len());
        out.push(TypeDecl {
            at: index,
            name: name.text.to_string(),
            kind: if token.text == "interface" { TypeKind::Interface } else { TypeKind::Class },
            body: level + 1,
            close,
        });
    }
    out
}

fn matching_paren(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.kind != Kind::Punct {
            continue;
        }
        match token.text.as_ref() {
            "(" => depth += 1,
            ")" => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// True when `(` starts the argument list of an annotation rather than a method.
fn is_annotation_paren(tokens: &[Token<'_>], open: usize) -> bool {
    let Some(name_idx) = open.checked_sub(1) else { return false };
    if tokens.get(name_idx).is_none_or(|token| token.kind != Kind::Word) {
        return false;
    }
    let mut at = name_idx;
    while at >= 2
        && tokens[at - 1].kind == Kind::Punct
        && tokens[at - 1].text == "."
        && tokens[at - 2].kind == Kind::Word
    {
        at -= 2;
    }
    at >= 1 && tokens[at - 1].kind == Kind::Punct && tokens[at - 1].text == "@"
}

fn parameter_type(piece: &[&Token<'_>]) -> Option<String> {
    let mut words = Vec::new();
    let mut angle = 0i32;
    let mut i = 0usize;
    while i < piece.len() {
        let token = piece[i];
        if token.kind == Kind::Punct && token.text == "@" {
            i += 1;
            if i < piece.len() && piece[i].kind == Kind::Word {
                i += 1;
                while i + 1 < piece.len()
                    && piece[i].kind == Kind::Punct
                    && piece[i].text == "."
                    && piece[i + 1].kind == Kind::Word
                {
                    i += 2;
                }
                if i < piece.len() && piece[i].kind == Kind::Punct && piece[i].text == "(" {
                    let mut depth = 0i32;
                    let mut at = i;
                    while at < piece.len() {
                        if piece[at].kind == Kind::Punct && piece[at].text == "(" {
                            depth += 1;
                        } else if piece[at].kind == Kind::Punct && piece[at].text == ")" {
                            depth -= 1;
                            if depth == 0 {
                                at += 1;
                                break;
                            }
                        }
                        at += 1;
                    }
                    i = at;
                }
            }
            continue;
        }
        if token.kind == Kind::Punct {
            match token.text.as_ref() {
                "<" => angle += 1,
                ">" => angle = (angle - 1).max(0),
                _ => {}
            }
            i += 1;
            continue;
        }
        if token.kind == Kind::Word && angle == 0 && token.text != "final" {
            words.push(token.text.as_ref());
        }
        i += 1;
    }
    if words.is_empty() {
        return None;
    }
    let type_name = if words.len() >= 2 { words[words.len() - 2] } else { words[0] };
    Some(type_name.to_owned())
}

fn parameter_types(tokens: &[Token<'_>], open: usize) -> Vec<String> {
    let Some(close) = matching_paren(tokens, open) else { return Vec::new() };
    let mut pieces: Vec<Vec<&Token<'_>>> = vec![Vec::new()];
    let mut angle = 0i32;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    for token in &tokens[open + 1..close] {
        if token.kind == Kind::Punct {
            match token.text.as_ref() {
                "(" => paren += 1,
                ")" => paren -= 1,
                "[" => bracket += 1,
                "]" => bracket -= 1,
                "<" => angle += 1,
                ">" => angle = (angle - 1).max(0),
                "," if angle == 0 && paren == 0 && bracket == 0 => {
                    pieces.push(Vec::new());
                    continue;
                }
                _ => {}
            }
        }
        pieces.last_mut().unwrap().push(token);
    }
    pieces.iter().filter_map(|piece| parameter_type(piece)).collect()
}

fn equals_before_name(tokens: &[Token<'_>], name_idx: usize, body: i32, depth: &[i32]) -> bool {
    let mut i = name_idx;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    while i > 0 {
        i -= 1;
        let token = &tokens[i];
        if depth.get(i).copied() != Some(body) {
            continue;
        }
        if token.kind == Kind::Punct {
            match token.text.as_ref() {
                ")" => paren += 1,
                "(" => paren -= 1,
                "]" => bracket += 1,
                "[" => bracket -= 1,
                ";" | "{" | "}" if paren == 0 && bracket == 0 => return false,
                "=" if paren == 0 && bracket == 0 => return true,
                _ => {}
            }
        }
    }
    false
}

/// Parameter-list starts that look like method declarations in one type body.
fn method_declarations(tokens: &[Token<'_>], decl: &TypeDecl, depth: &[i32]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut i = decl.at + 1;
    while i < decl.close {
        if depth.get(i).copied() != Some(decl.body) {
            i += 1;
            continue;
        }
        let token = &tokens[i];
        if token.kind != Kind::Punct || token.text != "(" {
            i += 1;
            continue;
        }
        if is_annotation_paren(tokens, i) {
            i = matching_paren(tokens, i).map(|at| at + 1).unwrap_or(decl.close);
            continue;
        }
        let Some(name_idx) = i.checked_sub(1) else {
            i += 1;
            continue;
        };
        let name_token = &tokens[name_idx];
        if name_token.kind != Kind::Word || KEYWORDS.contains(&name_token.text.as_ref()) {
            i += 1;
            continue;
        }
        if name_idx == 0 {
            i += 1;
            continue;
        }
        let before = &tokens[name_idx - 1];
        let plausible = (before.kind == Kind::Word)
            || (before.kind == Kind::Punct && (before.text == ">" || before.text == "]"));
        if !plausible || equals_before_name(tokens, name_idx, decl.body, depth) {
            i += 1;
            continue;
        }
        let Some(close) = matching_paren(tokens, i) else { break };
        let mut after = close + 1;
        if after < tokens.len()
            && tokens[after].kind == Kind::Word
            && tokens[after].text == "throws"
        {
            after += 1;
            while after < tokens.len()
                && !(tokens[after].kind == Kind::Punct
                    && (tokens[after].text == "{" || tokens[after].text == ";"))
            {
                after += 1;
            }
        }
        if after >= tokens.len()
            || tokens[after].kind != Kind::Punct
            || (tokens[after].text != "{" && tokens[after].text != ";")
        {
            i += 1;
            continue;
        }
        out.push((i, name_token.text.to_string()));
        i = close + 1;
    }
    out
}

fn types_from_parts<F>(
    tokens: &[Token<'_>],
    annotations: &[Ann<'_>],
    depth: &[i32],
    consts: &BTreeMap<String, String>,
    resolve: &mut F,
) -> Vec<ClassInfo>
where
    F: FnMut(&str) -> Option<String>,
{
    let owners = owners_of(tokens, annotations, depth);
    let mut types = Vec::new();
    for decl in type_declarations(tokens, depth) {
        let mut methods: BTreeMap<usize, MethodInfo> = BTreeMap::new();
        for (index, ann) in annotations.iter().enumerate() {
            if owners.get(index).copied().flatten() != Some(decl.at) {
                continue;
            }
            if depth.get(ann.start).copied() != Some(decl.body) {
                continue;
            }
            let Some(http) = verb(&ann.name) else { continue };
            let Some((name, open)) = method_after(tokens, ann.end, decl.body, depth) else {
                continue;
            };
            if open >= decl.close {
                continue;
            }
            let methods_vec = if http.is_empty() {
                request_methods(&ann.args)
            } else {
                vec![http.to_string()]
            };
            let paths = paths_of(&ann.args, consts, resolve);
            let name_token = &tokens[open - 1];
            methods.entry(open).or_insert(MethodInfo {
                name,
                parameters: parameter_types(tokens, open),
                mapping: Some(MethodMapping {
                    methods: methods_vec,
                    paths,
                    line: ann.line,
                    col: ann.col,
                }),
                line: name_token.line,
                col: name_token.col,
            });
        }
        for (open, name) in method_declarations(tokens, &decl, depth) {
            if methods.contains_key(&open) {
                continue;
            }
            let name_token = &tokens[open - 1];
            methods.insert(
                open,
                MethodInfo {
                    name,
                    parameters: parameter_types(tokens, open),
                    mapping: None,
                    line: name_token.line,
                    col: name_token.col,
                },
            );
        }
        types.push(ClassInfo {
            name: decl.name,
            kind: decl.kind,
            mappings: class_mappings(tokens, annotations, depth, consts, decl.at, resolve),
            parents: parents(tokens, decl.at),
            methods: methods.into_values().collect(),
        });
    }
    types
}

/// Every type declaration in the file, with a resolver for constants declared
/// in other files.
pub fn types(text: &str) -> Vec<ClassInfo> {
    types_with(text, &mut |_: &str| None)
}

/// `types` plus a resolver for constants declared in other files.
pub fn types_with<F>(text: &str, resolve: &mut F) -> Vec<ClassInfo>
where
    F: FnMut(&str) -> Option<String>,
{
    if !text.contains('@') && !text.contains("implements") && !text.contains("extends") {
        return Vec::new();
    }
    let tokens = tokenize(text);
    let consts = constants(&tokens);
    let depth = depths(&tokens);
    let annotations = annotations_of(&tokens);
    types_from_parts(&tokens, &annotations, &depth, &consts, resolve)
}

/// The named type declaration and its methods, with a resolver for constants
/// declared in other files.
pub fn class_info_with<F>(text: &str, name: &str, resolve: &mut F) -> Option<ClassInfo>
where
    F: FnMut(&str) -> Option<String>,
{
    types_with(text, resolve)
        .into_iter()
        .find(|info| info.name == name)
}

/// The HTTP methods of a `method` attribute, in either the single or the array
/// form: `method = RequestMethod.GET`, `method = {RequestMethod.GET, ...}`.
fn request_methods(args: &[Token<'_>]) -> Vec<String> {
    let mut methods = Vec::new();
    for part in split(args, ",") {
        let is_named = part.len() >= 3
            && part[0].kind == Kind::Word
            && part[0].text == "method"
            && part[1].kind == Kind::Punct
            && part[1].text == "=";
        if !is_named {
            continue;
        }
        let mut expr = &part[2..];
        let braced = expr.len() >= 2 && is_brace(&expr[0]) && is_close(&expr[expr.len() - 1]);
        if braced {
            expr = &expr[1..expr.len() - 1];
        }
        for element in split(expr, ",") {
            if let Some(method) = method_constant(&element) {
                methods.push(method);
            }
        }
    }
    methods.sort();
    methods.dedup();
    methods
}

/// `RequestMethod.GET` and `GET` both name the method `GET`.
fn method_constant(tokens: &[Token<'_>]) -> Option<String> {
    let last = tokens.iter().rev().find(|token| token.kind == Kind::Word)?;
    Some(last.text.to_uppercase())
}

fn is_close(token: &Token<'_>) -> bool {
    token.kind == Kind::Punct && (token.text == "}" || token.text == "]")
}

fn join(base: &str, path: &str) -> String {
    let segments: Vec<&str> = [base, path]
        .iter()
        .flat_map(|part| part.split('/'))
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    }
}

/// Prefix a route path with an inherited class-level mapping.
pub fn join_paths(base: &str, path: &str) -> String {
    join(base, path)
}

fn routes_from_types(types: &[ClassInfo]) -> Vec<Route> {
    let mut routes = Vec::new();
    for info in types {
        let class_paths = info.mappings.clone().unwrap_or_else(|| vec![String::new()]);
        for method in &info.methods {
            let Some(mapping) = &method.mapping else { continue };
            for class_path in &class_paths {
                for method_path in &mapping.paths {
                    routes.push(Route {
                        methods: mapping.methods.clone(),
                        path: join(class_path, method_path),
                        handler: format!("{}.{}", info.name, method.name),
                        line: mapping.line,
                        col: mapping.col,
                        source: None,
                    });
                }
            }
        }
    }
    routes
}

/// Every endpoint a Java source file declares.
pub fn scan_java(text: &str) -> Vec<Route> {
    scan_java_with(text, &mut |_: &str| None)
}

/// `scan_java` plus a resolver for constants declared in other files. The
/// resolver is asked only for names this file does not declare, so same-file
/// declarations always win.
pub fn scan_java_with<F>(text: &str, resolve: &mut F) -> Vec<Route>
where
    F: FnMut(&str) -> Option<String>,
{
    routes_from_types(&types_with(text, resolve))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_part_it_can_resolve() {
        let source = r#"
import org.springframework.web.bind.annotation.RestController;

@RestController
@RequestMapping(ExternalPaths.CONTEXT_PATH + "/api/orders/{orderId}")
public class OrderController {
    @PostMapping("/items")
    public Result items() {
        return null;
    }
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].methods, vec!["POST"]);
        assert_eq!(routes[0].path, "/api/orders/{orderId}/items");
        assert_eq!(routes[0].handler, "OrderController.items");
    }

    #[test]
    fn a_method_suffix_appends_to_a_prefixed_variable_path() {
        let source = r#"
@RestController
@RequestMapping(ExternalPaths.CONTEXT_PATH + "/api/orders/{orderId}")
class OrderDetailsController {
    @GetMapping("/details/get")
    public void details() {}
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].methods, vec!["GET"]);
        assert_eq!(routes[0].path, "/api/orders/{orderId}/details/get");
    }

    #[test]
    fn an_unresolved_piece_in_the_middle_keeps_both_literals() {
        let source = r#"
@RestController
class CutController {
    @PostMapping("/a" + External.CTX + "/b")
    public void cut() {}
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, "/a/b");
    }

    #[test]
    fn an_unresolved_piece_before_a_tail_keeps_the_tail() {
        let source = r#"
@RestController
@RequestMapping("/api/orders/{orderId}" + ExternalPaths.CONTEXT_PATH + "/history")
class OrderHistoryController {
    @GetMapping("/get")
    public void get() {}
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].methods, vec!["GET"]);
        assert_eq!(routes[0].path, "/api/orders/{orderId}/history/get");
    }

    #[test]
    fn a_resolved_piece_between_literals_still_assembles() {
        let source = r#"
class Api {
    public static final String BASE = "/api";
}

@RestController
class OrderController {
    @RequestMapping("/a" + Api.BASE + "/b")
    public void both() {}
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, "/a/api/b");
    }

    #[test]
    fn resolves_constants_declared_in_the_same_file() {
        let source = r#"
class Api {
    public static final String BASE = "/api";
}

@RestController
@RequestMapping(Api.BASE + "/orders")
class OrderController {
    @GetMapping(path = "/{id}", produces = "application/json")
    public Order one() {
        return null;
    }
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, "/api/orders/{id}");
    }

    #[test]
    fn a_method_without_a_class_mapping_still_maps() {
        let source = r#"
@RestController
class PingController {
    @RequestMapping(value = "/ping", method = RequestMethod.HEAD)
    public String ping() {
        return "pong";
    }
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes[0].methods, vec!["HEAD"]);
        assert_eq!(routes[0].path, "/ping");
    }

    #[test]
    fn a_bare_request_mapping_has_no_method() {
        let source = r#"
@RestController
class PingController {
    @RequestMapping("/ping")
    public String ping() {
        return "pong";
    }
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert!(routes[0].methods.is_empty());
    }

    #[test]
    fn an_array_of_methods_sets_every_verb() {
        let source = r#"
@RestController
class MultiController {
    @RequestMapping(value = "/multi", method = {RequestMethod.GET, RequestMethod.POST})
    public void multi() {}
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].methods, vec!["GET", "POST"]);
    }

    #[test]
    fn fully_qualified_annotation_names_are_recognized() {
        let source = r#"
@org.springframework.web.bind.annotation.RestController
@org.springframework.web.bind.annotation.RequestMapping("/api/orders")
class OrderController {
    @org.springframework.web.bind.annotation.GetMapping("/{id}")
    public Order one() {
        return null;
    }
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].methods, vec!["GET"]);
        assert_eq!(routes[0].path, "/api/orders/{id}");
        assert_eq!(routes[0].handler, "OrderController.one");
    }

    #[test]
    fn path_arrays_produce_one_route_per_element() {
        for mapping in [
            r#"@RequestMapping({"/a", "/b"})"#,
            r#"@RequestMapping(path = {"/a", "/b"})"#,
        ] {
            let source = format!(
                r#"
@RestController
class BothController {{
    {mapping}
    public void both() {{}}
}}
"#
            );
            let routes = scan_java(&source);
            let paths: Vec<&str> = routes.iter().map(|route| route.path.as_str()).collect();
            assert_eq!(paths, vec!["/a", "/b"], "mapping: {mapping}");
        }
    }
    #[test]
    fn a_resolver_answers_a_name_the_file_does_not_declare() {
        let source = r#"
@RestController
class OrderController {
    @GetMapping(BASE + "/orders")
    public void orders() {}
}
"#;
        let mut asked = Vec::new();
        let mut resolve = |name: &str| {
            asked.push(name.to_owned());
            (name == "BASE").then(|| "/api".to_owned())
        };
        let routes = scan_java_with(source, &mut resolve);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, "/api/orders");
        assert_eq!(asked, vec!["BASE"]);
    }

    #[test]
    fn a_class_level_name_can_come_from_the_resolver() {
        let source = r#"
@RestController
@RequestMapping(CTX + "/orders")
class OrderController {
    @GetMapping("/{id}")
    public void one() {}
}
"#;
        let mut resolve = |name: &str| (name == "CTX").then(|| "/api".to_owned());
        let routes = scan_java_with(source, &mut resolve);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, "/api/orders/{id}");
    }

    #[test]
    fn same_file_constants_win_over_the_resolver() {
        let source = r#"
class Paths {
    public static final String BASE = "/local";
}

@RestController
class OrderController {
    @GetMapping(BASE + "/orders")
    public void orders() {}
}
"#;
        let mut called = false;
        let mut resolve = |_: &str| {
            called = true;
            Some("/remote".to_owned())
        };
        let routes = scan_java_with(source, &mut resolve);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, "/local/orders");
        assert!(!called);
    }

    #[test]
    fn a_resolver_miss_follows_the_path_assembly_rule() {
        let source = r#"
@RestController
class CutController {
    @PostMapping("/a" + External.CTX + "/b")
    public void cut() {}
}
"#;
        let mut resolve = |_: &str| None;
        let routes = scan_java_with(source, &mut resolve);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, "/a/b");
    }

    #[test]
    fn a_file_without_annotations_returns_no_routes() {
        let source = "public class Plain {\n    public void run() { System.out.println(\"plain\"); }\n}";
        assert!(scan_java(source).is_empty());
    }

    #[test]
    fn string_escapes_stay_unescaped() {
        let routes = scan_java(
            "@RestController\nclass C {\n    @GetMapping(\"/a\\tb\\n\")\n    public void one() {}\n}\n",
        );
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].path, "/a\tb\n");
    }

    #[test]
    fn each_controller_in_a_file_keeps_its_own_prefix_and_name() {
        let source = r#"
@RequestMapping("/first")
class FirstController {
    @GetMapping("/one")
    public void one() {}
}

@RequestMapping("/second")
class SecondController {
    @GetMapping("/two")
    public void two() {}
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].path, "/first/one");
        assert_eq!(routes[0].handler, "FirstController.one");
        assert_eq!(routes[1].path, "/second/two");
        assert_eq!(routes[1].handler, "SecondController.two");
    }

    #[test]
    fn a_controller_without_a_class_mapping_keeps_its_own_name() {
        let source = r#"
@RequestMapping("/first")
class FirstController {
    @GetMapping("/one")
    public void one() {}
}

class SecondController {
    @GetMapping("/two")
    public void two() {}
}
"#;
        let routes = scan_java(source);
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].path, "/first/one");
        assert_eq!(routes[1].path, "/two");
        assert_eq!(routes[1].handler, "SecondController.two");
    }

    #[test]
    fn a_trailing_comma_in_a_path_array_is_ignored() {
        let source = r#"
@RestController
class ArrayController {
    @GetMapping({"/a", "/b",})
    public void both() {}
}
"#;
        let routes = scan_java(source);
        let paths: Vec<&str> = routes.iter().map(|route| route.path.as_str()).collect();
        assert_eq!(paths, vec!["/a", "/b"]);
    }

    #[test]
    fn an_explicit_empty_array_element_is_still_a_route() {
        let source = r#"
@RestController
class ArrayController {
    @GetMapping({"", "/a"})
    public void both() {}
}
"#;
        let routes = scan_java(source);
        let paths: Vec<&str> = routes.iter().map(|route| route.path.as_str()).collect();
        assert_eq!(paths, vec!["/", "/a"]);
    }

    #[test]
    fn an_interface_method_keeps_its_mapping_and_parameter_types() {
        let source = r#"
interface OrderApi {
    @GetMapping("/orders/{id}")
    Object get(Long id);
}

@RestController
@RequestMapping("/admin")
class OrderController implements OrderApi {
    @Override
    public Object get(Long id) { return null; }
}
"#;
        let types = types(source);
        assert_eq!(types.len(), 2);
        let api = &types[0];
        assert_eq!(api.kind, TypeKind::Interface);
        assert_eq!(api.parents, Vec::<String>::new());
        assert_eq!(api.methods.len(), 1);
        let method = &api.methods[0];
        assert_eq!(method.name, "get");
        assert_eq!(method.parameters, vec!["Long"]);
        let mapping = method.mapping.as_ref().expect("interface mapping");
        assert_eq!(mapping.methods, vec!["GET"]);
        assert_eq!(mapping.paths, vec!["/orders/{id}"]);

        let controller = &types[1];
        assert_eq!(controller.kind, TypeKind::Class);
        assert_eq!(controller.parents, vec!["OrderApi"]);
        let implementation = &controller.methods[0];
        assert_eq!(implementation.name, "get");
        assert_eq!(implementation.parameters, vec!["Long"]);
        assert!(implementation.mapping.is_none());
    }

    #[test]
    fn override_matching_uses_simple_parameter_types() {
        let source = r#"
interface Api {
    @PostMapping("/one")
    void run(java.util.List<Foo> items, final String name);
}
"#;
        let types = types(source);
        let method = &types[0].methods[0];
        assert_eq!(method.parameters, vec!["List", "String"]);
    }
}
