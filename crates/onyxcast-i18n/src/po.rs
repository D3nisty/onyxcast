//! A small reader and writer for gettext `.po` files: what Onyxcast's one
//! catalog uses (contexts, plurals, multi-line strings, the fuzzy flag),
//! nothing more.

use std::fmt::Write as _;

/// One message of a `.po` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// `msgctxt`; empty for none.
    pub context: String,
    pub msgid: String,
    /// `msgid_plural`; empty for a message without plural forms.
    pub plural: String,
    /// `msgstr`, or `msgstr[0]`, `msgstr[1]`, … for a plural message.
    /// Empty strings are untranslated.
    pub msgstr: Vec<String>,
    /// `#: file:line` references, one per place the message is used.
    pub references: Vec<String>,
    /// `#.` comments for translators.
    pub comments: Vec<String>,
    /// Marked `#, fuzzy`: the translation needs a look and isn't used.
    pub fuzzy: bool,
}

impl Entry {
    /// Translated: every form has text and it isn't fuzzy.
    pub fn is_translated(&self) -> bool {
        !self.fuzzy && !self.msgstr.is_empty() && self.msgstr.iter().all(|s| !s.is_empty())
    }

    /// The key a message is looked up by.
    pub fn key(&self) -> (&str, &str) {
        (&self.context, &self.msgid)
    }
}

/// The messages of a `.po` file, without the header entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    /// The header's `Plural-Forms` line, e.g. `nplurals=2; plural=(n != 1);`.
    pub plural_forms: String,
    pub entries: Vec<Entry>,
}

/// Why a `.po` file could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    None,
    Context,
    Msgid,
    Plural,
    Msgstr(usize),
}

/// Reads a `.po` file. Obsolete entries (`#~`) are skipped.
pub fn parse(text: &str) -> Result<Catalog, ParseError> {
    let mut catalog = Catalog::default();
    let mut entry = Entry::default();
    let mut field = Field::None;
    // Whether `entry` has a msgid yet; a new msgctxt/msgid/comment after a
    // msgstr starts the next entry.
    let mut started = false;
    let mut after_msgstr = false;

    let finish = |entry: &mut Entry, catalog: &mut Catalog| {
        let done = std::mem::take(entry);
        if done.msgid.is_empty() && done.context.is_empty() {
            // The header.
            if let Some(header) = done.msgstr.first() {
                for line in header.lines() {
                    if let Some(value) = line.strip_prefix("Plural-Forms:") {
                        catalog.plural_forms = value.trim().to_owned();
                    }
                }
            }
        } else {
            catalog.entries.push(done);
        }
    };

    for (index, raw) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = raw.trim();
        let error = |message: &str| ParseError {
            line: line_no,
            message: message.to_owned(),
        };
        if line.is_empty() || line.starts_with("#~") {
            continue;
        }
        let starts_entry = line.starts_with('#')
            || line.starts_with("msgctxt")
            || (line.starts_with("msgid") && !line.starts_with("msgid_plural"));
        if starts_entry && after_msgstr {
            finish(&mut entry, &mut catalog);
            started = false;
            after_msgstr = false;
            field = Field::None;
        }
        if let Some(comment) = line.strip_prefix('#') {
            if let Some(reference) = comment.strip_prefix(':') {
                entry
                    .references
                    .extend(reference.split_whitespace().map(str::to_owned));
            } else if let Some(flags) = comment.strip_prefix(',') {
                if flags.split(',').any(|f| f.trim() == "fuzzy") {
                    entry.fuzzy = true;
                }
            } else if let Some(note) = comment.strip_prefix('.') {
                entry.comments.push(note.trim().to_owned());
            }
            continue;
        }
        let (keyword, rest) = match line.find('"') {
            Some(quote) => (line[..quote].trim(), &line[quote..]),
            None => return Err(error("expected a quoted string")),
        };
        let value = unquote(rest).ok_or_else(|| error("malformed string"))?;
        match keyword {
            "" => {}
            "msgctxt" => {
                field = Field::Context;
                entry.context.clear();
            }
            "msgid" => {
                field = Field::Msgid;
                started = true;
            }
            "msgid_plural" => field = Field::Plural,
            "msgstr" => {
                field = Field::Msgstr(0);
                after_msgstr = true;
            }
            other => {
                let index = other
                    .strip_prefix("msgstr[")
                    .and_then(|s| s.strip_suffix(']'))
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or_else(|| error("unknown keyword"))?;
                field = Field::Msgstr(index);
                after_msgstr = true;
            }
        }
        match field {
            Field::None => return Err(error("string without a keyword")),
            Field::Context => entry.context.push_str(&value),
            Field::Msgid => entry.msgid.push_str(&value),
            Field::Plural => entry.plural.push_str(&value),
            Field::Msgstr(i) => {
                if entry.msgstr.len() <= i {
                    entry.msgstr.resize(i + 1, String::new());
                }
                entry.msgstr[i].push_str(&value);
            }
        }
    }
    if started || after_msgstr {
        finish(&mut entry, &mut catalog);
    }
    Ok(catalog)
}

/// `"text"` → `text`, with C escapes undone.
fn unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    Some(out)
}

/// `text` → `"text"`, escaped for a `.po` file.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Writes a keyword and its string; a string with line breaks is split
/// after each one, as gettext tools do.
fn write_field(out: &mut String, keyword: &str, value: &str) {
    if value.contains('\n') && value.trim_end_matches('\n').contains('\n') {
        let _ = writeln!(out, "{keyword} \"\"");
        for part in value.split_inclusive('\n') {
            let _ = writeln!(out, "{}", quote(part));
        }
    } else {
        let _ = writeln!(out, "{keyword} {}", quote(value));
    }
}

/// Writes a catalog with the given header text (the msgstr of the empty
/// msgid, e.g. `Content-Type: …\nPlural-Forms: …\n`).
pub fn write(catalog: &Catalog, header: &str) -> String {
    let mut out = String::new();
    out.push_str("msgid \"\"\n");
    write_field(&mut out, "msgstr", header);
    for entry in &catalog.entries {
        out.push('\n');
        for comment in &entry.comments {
            let _ = writeln!(out, "#. {comment}");
        }
        for reference in &entry.references {
            let _ = writeln!(out, "#: {reference}");
        }
        if entry.fuzzy {
            out.push_str("#, fuzzy\n");
        }
        if !entry.context.is_empty() {
            write_field(&mut out, "msgctxt", &entry.context);
        }
        write_field(&mut out, "msgid", &entry.msgid);
        if entry.plural.is_empty() {
            write_field(
                &mut out,
                "msgstr",
                entry.msgstr.first().map_or("", String::as_str),
            );
        } else {
            write_field(&mut out, "msgid_plural", &entry.plural);
            let forms = entry.msgstr.len().max(2);
            for i in 0..forms {
                write_field(
                    &mut out,
                    &format!("msgstr[{i}]"),
                    entry.msgstr.get(i).map_or("", String::as_str),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"
"Plural-Forms: nplurals=2; plural=(n != 1);\n"

#: ui/panels.slint:10
msgid "Add"
msgstr "Hinzufügen"

#, fuzzy
msgid "Old"
msgstr "Alt"

msgctxt "menu"
msgid "Say \"hi\"\n"
"again"
msgstr "Sag \"hallo\"\n"
"nochmal"

msgid "{n} source"
msgid_plural "{n} sources"
msgstr[0] "{n} Quelle"
msgstr[1] "{n} Quellen"

#~ msgid "Gone"
#~ msgstr "Weg"
"#;

    #[test]
    fn parses_entries_contexts_plurals_and_flags() {
        let catalog = parse(SAMPLE).unwrap();
        assert_eq!(catalog.plural_forms, "nplurals=2; plural=(n != 1);");
        assert_eq!(catalog.entries.len(), 4);
        let add = &catalog.entries[0];
        assert_eq!(add.msgid, "Add");
        assert_eq!(add.msgstr, vec!["Hinzufügen"]);
        assert_eq!(add.references, vec!["ui/panels.slint:10"]);
        assert!(add.is_translated());
        assert!(!catalog.entries[1].is_translated());
        let quoted = &catalog.entries[2];
        assert_eq!(quoted.context, "menu");
        assert_eq!(quoted.msgid, "Say \"hi\"\nagain");
        assert_eq!(quoted.msgstr, vec!["Sag \"hallo\"\nnochmal"]);
        let plural = &catalog.entries[3];
        assert_eq!(plural.plural, "{n} sources");
        assert_eq!(plural.msgstr, vec!["{n} Quelle", "{n} Quellen"]);
    }

    #[test]
    fn write_then_parse_round_trips() {
        let catalog = parse(SAMPLE).unwrap();
        let text = write(
            &catalog,
            "Content-Type: text/plain; charset=UTF-8\nPlural-Forms: nplurals=2; plural=(n != 1);\n",
        );
        assert_eq!(parse(&text).unwrap(), catalog);
    }
}
