//! Finds the translatable texts in the sources, for `cargo xtask i18n` and
//! the test that the catalog is complete.
//!
//! - `.slint` files: every `@tr("…")`, with its context (`@tr("ctx" => "…")`)
//!   and plural (`@tr("{n} file" | "{n} files" % n)`).
//! - `.rs` files: every `tr!("…")`, `tr_noop!("…")`, `trc!("ctx", "…")` and
//!   `trn!("{n} file", "{n} files", n)`, and the string literals on a line
//!   marked `// i18n` (texts that still need wrapping, so translators can
//!   start on them).
//!
//! Comments are skipped, so examples in doc comments are not extracted.

/// A translatable text and where it is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub context: String,
    pub msgid: String,
    /// Empty without plural forms.
    pub plural: String,
    /// `path:line`.
    pub reference: String,
}

/// The texts of one `.slint` file. `path` is only used in references.
pub fn slint(path: &str, text: &str) -> Vec<Message> {
    let mut out = Vec::new();
    let mut scanner = Scanner::new(text, Lang::Slint);
    while let Some(token) = scanner.next_token() {
        let Token::Code(at) = token else { continue };
        if !scanner.src[at..].starts_with("@tr(") {
            continue;
        }
        let line = scanner.line_of(at);
        scanner.pos = at + 4;
        let Some(first) = scanner.literal_after_space() else {
            continue;
        };
        let (context, msgid) = if scanner.eat("=>") {
            match scanner.literal_after_space() {
                Some(msgid) => (first, msgid),
                None => continue,
            }
        } else {
            (String::new(), first)
        };
        let plural = if scanner.eat("|") {
            scanner.literal_after_space().unwrap_or_default()
        } else {
            String::new()
        };
        out.push(Message {
            context,
            msgid,
            plural,
            reference: format!("{path}:{line}"),
        });
    }
    out
}

/// The texts of one `.rs` file. `path` is only used in references.
pub fn rust(path: &str, text: &str) -> Vec<Message> {
    let mut out = Vec::new();
    let mut scanner = Scanner::new(text, Lang::Rust);
    // Lines marked `// i18n`, and the literals seen on each line outside a
    // tr! call.
    let mut marked_lines = Vec::new();
    let mut loose: Vec<(usize, String)> = Vec::new();
    while let Some(token) = scanner.next_token() {
        match token {
            Token::Comment(start, end) => {
                let comment = &scanner.src[start..end];
                if comment.trim_start_matches('/').trim() == "i18n" {
                    marked_lines.push(scanner.line_of(start));
                }
            }
            Token::Literal(start, value) => loose.push((scanner.line_of(start), value)),
            Token::Code(at) => {
                let rest = &scanner.src[at..];
                let macro_name = ["tr!(", "trc!(", "trn!(", "tr_noop!("]
                    .into_iter()
                    .find(|m| rest.starts_with(m));
                let Some(macro_name) = macro_name else {
                    continue;
                };
                // Not the end of another name, e.g. `str!(`.
                let before = scanner.src[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let line = scanner.line_of(at);
                scanner.pos = at + macro_name.len();
                let Some(first) = scanner.literal_after_space() else {
                    continue;
                };
                let message = match macro_name {
                    "trc!(" => {
                        if !scanner.eat(",") {
                            continue;
                        }
                        let Some(msgid) = scanner.literal_after_space() else {
                            continue;
                        };
                        (first, msgid, String::new())
                    }
                    "trn!(" => {
                        if !scanner.eat(",") {
                            continue;
                        }
                        let Some(plural) = scanner.literal_after_space() else {
                            continue;
                        };
                        (String::new(), first, plural)
                    }
                    _ => (String::new(), first, String::new()),
                };
                out.push(Message {
                    context: message.0,
                    msgid: message.1,
                    plural: message.2,
                    reference: format!("{path}:{line}"),
                });
            }
        }
    }
    for (line, value) in loose {
        if marked_lines.contains(&line) && value.chars().any(char::is_alphabetic) {
            out.push(Message {
                context: String::new(),
                msgid: value,
                plural: String::new(),
                reference: format!("{path}:{line}"),
            });
        }
    }
    out
}

/// A string literal that sets a visible property in a `.slint` file but
/// isn't wrapped in `@tr(…)`: `(line, property, literal)`.
///
/// Looked at: `text`, `title`, `label`, `placeholder`, `placeholder-text`,
/// `tooltip`, `hint`, `heading`, `accessible-label`,
/// `accessible-description` and `accessible-placeholder-text`, including
/// literals in their conditional branches. Literals without a letter (symbols,
/// numbers) and those listed in `allowed` are fine.
pub fn untranslated_slint(text: &str, allowed: &[&str]) -> Vec<(usize, String, String)> {
    const VISIBLE: [&str; 11] = [
        "text",
        "title",
        "label",
        "placeholder",
        "placeholder-text",
        "tooltip",
        "hint",
        "heading",
        "accessible-label",
        "accessible-description",
        "accessible-placeholder-text",
    ];
    let mut out = Vec::new();
    let mut scanner = Scanner::new(text, Lang::Slint);
    // The property whose binding we are in, and where its `@tr(` calls end.
    let mut property: Option<String> = None;
    let mut tr_depth: Option<usize> = None;
    let mut paren_depth = 0usize;
    while let Some(token) = scanner.next_token() {
        match token {
            Token::Comment(..) => {}
            Token::Code(at) => {
                let rest = &scanner.src[at..];
                let c = rest.chars().next().unwrap_or(' ');
                if rest.starts_with("@tr(") {
                    tr_depth.get_or_insert(paren_depth);
                    paren_depth += 1;
                    scanner.pos = at + 4;
                    continue;
                }
                match c {
                    '(' => paren_depth += 1,
                    ')' => {
                        paren_depth = paren_depth.saturating_sub(1);
                        if tr_depth == Some(paren_depth) {
                            tr_depth = None;
                        }
                    }
                    ';' | '{' | '}' => property = None,
                    _ => {}
                }
                // `name:` starts a binding (not `name: =>`, not `::`).
                if (c.is_alphabetic() || c == '-')
                    && !scanner.src[..at]
                        .chars()
                        .next_back()
                        .is_some_and(|p| p.is_alphanumeric() || p == '-' || p == '_' || p == '.')
                {
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                        .collect();
                    let after = rest[name.len()..].trim_start();
                    if after.starts_with(':') && !after.starts_with("::") {
                        property = VISIBLE.contains(&name.as_str()).then(|| name.clone());
                    } else if after.starts_with("<=>") || after.starts_with(":=") {
                        property = None;
                    }
                    scanner.pos = at + name.len();
                }
            }
            Token::Literal(start, value) => {
                let Some(name) = &property else { continue };
                if tr_depth.is_some()
                    || !value.chars().any(char::is_alphabetic)
                    || allowed.contains(&value.as_str())
                {
                    continue;
                }
                // A comparison such as `kind == "live"` is not shown.
                let before = scanner.src[..start].trim_end();
                if before.ends_with("==") || before.ends_with("!=") {
                    continue;
                }
                let after = scanner.src[scanner.pos..].trim_start();
                if after.starts_with("==") || after.starts_with("!=") {
                    continue;
                }
                out.push((scanner.line_of(start), name.clone(), value));
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Slint,
    Rust,
}

enum Token {
    /// A code character at this byte offset.
    Code(usize),
    /// A comment from start to end (byte offsets).
    Comment(usize, usize),
    /// A string literal starting at this offset, with its value.
    Literal(usize, String),
}

struct Scanner<'a> {
    src: &'a str,
    pos: usize,
    lang: Lang,
}

impl<'a> Scanner<'a> {
    fn new(src: &'a str, lang: Lang) -> Self {
        Self { src, pos: 0, lang }
    }

    fn line_of(&self, offset: usize) -> usize {
        self.src[..offset].matches('\n').count() + 1
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    /// Skips whitespace and consumes `s` if it comes next.
    fn eat(&mut self, s: &str) -> bool {
        self.skip_space();
        if self.src[self.pos..].starts_with(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    fn skip_space(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    /// The string literal after optional whitespace, if one comes next.
    fn literal_after_space(&mut self) -> Option<String> {
        self.skip_space();
        let start = self.pos;
        match self.next_token() {
            Some(Token::Literal(at, value)) if at == start => Some(value),
            _ => {
                self.pos = start;
                None
            }
        }
    }

    fn next_token(&mut self) -> Option<Token> {
        let rest = &self.src[self.pos..];
        let c = rest.chars().next()?;
        let start = self.pos;
        if rest.starts_with("//") {
            let end = rest.find('\n').map_or(self.src.len(), |i| start + i);
            self.pos = end;
            return Some(Token::Comment(start, end));
        }
        if let Some(body) = rest.strip_prefix("/*") {
            let end = body.find("*/").map_or(self.src.len(), |i| start + i + 4);
            self.pos = end;
            return Some(Token::Comment(start, end));
        }
        if c == '"' {
            self.pos += 1;
            return Some(Token::Literal(start, self.string_body()));
        }
        if self.lang == Lang::Rust {
            // Raw strings: r"…", r#"…"#, br"…".
            let raw = rest.strip_prefix('b').unwrap_or(rest);
            if let Some(after_r) = raw.strip_prefix('r') {
                let hashes = after_r.chars().take_while(|&c| c == '#').count();
                if after_r[hashes..].starts_with('"')
                    && !self.src[..start]
                        .chars()
                        .next_back()
                        .is_some_and(|p| p.is_alphanumeric() || p == '_')
                {
                    let prefix = rest.len() - after_r.len() + hashes + 1;
                    let body_start = start + prefix;
                    let close = format!("\"{}", "#".repeat(hashes));
                    let end = self.src[body_start..]
                        .find(&close)
                        .map_or(self.src.len(), |i| body_start + i);
                    self.pos = (end + close.len()).min(self.src.len());
                    return Some(Token::Literal(start, self.src[body_start..end].to_owned()));
                }
            }
            if rest.starts_with("b\"") {
                self.pos += 2;
                return Some(Token::Literal(start, self.string_body()));
            }
            if c == '\'' {
                // A char literal ('x', '\n', '"') or a lifetime ('a).
                let mut chars = rest[1..].char_indices();
                match chars.next() {
                    Some((_, '\\')) => {
                        let end = rest[2..].find('\'').map_or(rest.len(), |i| i + 3);
                        self.pos += end;
                        return self.next_token();
                    }
                    Some((_, ch)) => {
                        let after = 1 + ch.len_utf8();
                        if rest[after..].starts_with('\'') {
                            self.pos += after + 1;
                            return self.next_token();
                        }
                    }
                    None => {}
                }
            }
        }
        self.pos += c.len_utf8();
        Some(Token::Code(start))
    }

    /// Reads a string's text after its opening quote, undoing escapes.
    fn string_body(&mut self) -> String {
        let mut out = String::new();
        let mut chars = self.src[self.pos..].char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    self.pos += i + 1;
                    return out;
                }
                '\\' => match chars.next() {
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, 'r')) => out.push('\r'),
                    Some((_, '0')) => out.push('\0'),
                    Some((_, 'u')) => {
                        let mut hex = String::new();
                        for (_, h) in chars.by_ref() {
                            match h {
                                '{' => {}
                                '}' => break,
                                h => hex.push(h),
                            }
                        }
                        if let Some(ch) =
                            u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                        {
                            out.push(ch);
                        }
                    }
                    // A Rust line continuation: the line break and the next
                    // line's indent are not part of the string.
                    Some((_, '\n' | '\r')) if self.lang == Lang::Rust => {
                        let mut next = chars.clone();
                        while let Some((_, w)) = next.next() {
                            if w.is_whitespace() {
                                chars = next.clone();
                            } else {
                                break;
                            }
                        }
                    }
                    Some((_, other)) => out.push(other),
                    None => break,
                },
                c => out.push(c),
            }
        }
        self.pos = self.src.len();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_slint_tr_calls() {
        let src = r#"
            // @tr("commented out")
            Text { text: @tr("Add source"); }
            Text { text: @tr("menu" => "Open"); }
            Text { text: @tr("{n} scene" | "{n} scenes" % count); }
            Text { text: @tr("Say \"{}\"", name); }
        "#;
        let found = slint("ui/a.slint", src);
        assert_eq!(found.len(), 4);
        assert_eq!(found[0].msgid, "Add source");
        assert_eq!(found[0].reference, "ui/a.slint:3");
        assert_eq!(found[1].context, "menu");
        assert_eq!(found[1].msgid, "Open");
        assert_eq!(found[2].msgid, "{n} scene");
        assert_eq!(found[2].plural, "{n} scenes");
        assert_eq!(found[3].msgid, "Say \"{}\"");
    }

    #[test]
    fn finds_rust_tr_calls_and_marked_lines() {
        let src = r#"
            /// tr!("doc example")
            let a = tr!("Scene");
            let b = onyxcast_i18n::tr!("Could not add {0}: {1}", name, err);
            let c = trc!("menu", "Open");
            let d = trn!("{n} source", "{n} sources", n);
            let q = '"';
            let e = tr!("Long \
                         line");
            let f = "Stream key"; // i18n
            let g = "not shown";
            let h = some_str!("nope");
            const I: &str = tr_noop!("Later");
        "#;
        let found = rust("src/a.rs", src);
        let ids: Vec<&str> = found.iter().map(|m| m.msgid.as_str()).collect();
        assert_eq!(
            ids,
            [
                "Scene",
                "Could not add {0}: {1}",
                "Open",
                "{n} source",
                "Long line",
                "Later",
                "Stream key"
            ]
        );
        assert_eq!(found[2].context, "menu");
        assert_eq!(found[3].plural, "{n} sources");
    }

    #[test]
    fn spots_unwrapped_slint_texts() {
        let src = r#"
            Text { text: "Hello"; }
            Text { text: @tr("Fine"); }
            Text { text: root.live ? @tr("Live") : "Offline"; }
            Text { text: root.kind == "live" ? @tr("Live") : ""; }
            Text { text: "×"; }
            Text { text: Icons.gear; }
            Button { accessible-label: "Close"; }
            Rectangle { property <string> mode: "add"; }
        "#;
        let found = untranslated_slint(src, &[]);
        let values: Vec<&str> = found.iter().map(|(_, _, v)| v.as_str()).collect();
        assert_eq!(values, ["Hello", "Offline", "Close"]);
        assert_eq!(found[0].0, 2);
        assert!(untranslated_slint(src, &["Hello", "Offline", "Close"]).is_empty());
    }
}
