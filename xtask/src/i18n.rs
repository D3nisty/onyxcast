//! `cargo xtask i18n`: brings the translation catalogs up to date with the
//! sources (`docs/concept.md` §5.17).
//!
//! Collects every `@tr(…)` of the `.slint` files and every `tr!`/`trc!`/`trn!`
//! (and line marked `// i18n`) of the Rust sources, then rewrites
//! `crates/onyxcast-ui/translations/<lang>/LC_MESSAGES/onyxcast-ui-slint.po`:
//! new texts come in untranslated, texts no longer used go, translations of
//! the others stay. `--with <file.po>` (repeatable) also takes translations
//! from other `.po` files, e.g. a translator's copy.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use onyxcast_i18n::po::{self, Catalog, Entry};
use onyxcast_i18n::sources;

use crate::workspace_root;

/// The languages with a catalog. English is the source and has none.
const LANGUAGES: [&str; 1] = ["de"];

fn catalog_path(root: &Path, language: &str) -> PathBuf {
    root.join("crates/onyxcast-ui/translations")
        .join(language)
        .join("LC_MESSAGES/onyxcast-ui-slint.po")
}

fn header(language: &str) -> String {
    format!(
        "Project-Id-Version: onyxcast\n\
         Language: {language}\n\
         MIME-Version: 1.0\n\
         Content-Type: text/plain; charset=UTF-8\n\
         Content-Transfer-Encoding: 8bit\n\
         Plural-Forms: nplurals=2; plural=(n != 1);\n"
    )
}

pub fn run(args: &[String]) -> Result<()> {
    let mut extra = Vec::new();
    let mut list = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--with" => {
                let path = args.next().context("--with needs a .po file")?;
                let text =
                    std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?;
                extra.push(po::parse(&text).with_context(|| format!("parsing {path}"))?);
            }
            "--list" => list = true,
            other => bail!("unknown option `{other}` (use --with <file.po> or --list)"),
        }
    }

    let root = workspace_root();
    let messages = sources::messages(&root);
    // One entry per text, with every place it's used.
    let mut entries: Vec<Entry> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for message in messages {
        let key = (message.context.clone(), message.msgid.clone());
        match index.get(&key) {
            Some(&i) => {
                entries[i].references.push(message.reference);
                if entries[i].plural.is_empty() {
                    entries[i].plural = message.plural;
                }
            }
            None => {
                index.insert(key, entries.len());
                entries.push(Entry {
                    context: message.context,
                    msgid: message.msgid,
                    plural: message.plural,
                    references: vec![message.reference],
                    ..Entry::default()
                });
            }
        }
    }

    for language in LANGUAGES {
        let path = catalog_path(&root, language);
        let old = match std::fs::read_to_string(&path) {
            Ok(text) => po::parse(&text).with_context(|| format!("parsing {}", path.display()))?,
            Err(_) => Catalog::default(),
        };
        let find = |catalog: &Catalog, entry: &Entry| -> Option<Entry> {
            catalog
                .entries
                .iter()
                .find(|e| e.key() == entry.key() && e.plural.is_empty() == entry.plural.is_empty())
                .cloned()
        };
        let mut untranslated = Vec::new();
        let new_entries: Vec<Entry> = entries
            .iter()
            .map(|entry| {
                let mut entry = entry.clone();
                let previous = find(&old, &entry);
                let translated = previous
                    .clone()
                    .filter(Entry::is_translated)
                    .or_else(|| {
                        extra
                            .iter()
                            .filter_map(|c| find(c, &entry))
                            .find(Entry::is_translated)
                    })
                    .or(previous);
                if let Some(found) = translated {
                    entry.msgstr = found.msgstr;
                    entry.fuzzy = found.fuzzy;
                    entry.comments = found.comments;
                }
                if !entry.is_translated() {
                    untranslated.push(entry.msgid.clone());
                }
                entry
            })
            .collect();
        let removed = old
            .entries
            .iter()
            .filter(|e| !index.contains_key(&(e.context.clone(), e.msgid.clone())))
            .count();
        let catalog = Catalog {
            plural_forms: String::new(),
            entries: new_entries,
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, po::write(&catalog, &header(language)))
            .with_context(|| format!("writing {}", path.display()))?;
        println!(
            "{language}: {} texts, {} untranslated, {removed} no longer used → {}",
            catalog.entries.len(),
            untranslated.len(),
            path.display()
        );
        if list {
            for msgid in &untranslated {
                println!("  {msgid:?}");
            }
        }
    }
    Ok(())
}
