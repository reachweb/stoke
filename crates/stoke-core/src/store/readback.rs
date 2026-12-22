//! Refuses content the loader couldn't read back.
//!
//! The loader limits the size, depth, and item count of a file, and one file over a limit stops the
//! whole project from loading. So the store parses the exact text it is about to write with the
//! loader's own rules, and turns a failure into a validation error before anything changes.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::codec::{
    CodecError, MAX_FRONTMATTER_BYTES, frontmatter_serializer_options, parse_frontmatter,
};
use crate::loader::{LoaderError, MAX_ENTRY_FILE_BYTES, parse_entry_bytes};
use crate::models::{Entry, MAX_MODEL_YAML_BYTES, ModelError, parse_yaml_mapping};
use crate::schema::FieldValue;
use crate::store::StoreError;
use crate::validation::{DiagnosticCategory, DiagnosticSeverity, ValidationDiagnostic};

/// Rule name of a refusal because of the loader's limits.
const UNSTORABLE_RULE: &str = "unstorable";

/// The values can't be written to a file that loads again: larger than `exceeded` bytes, or, when that
/// is `None`, too deeply nested or too many.
pub(super) fn unstorable(field_path: &str, exceeded: Option<usize>) -> StoreError {
    let message = match exceeded {
        Some(limit) => {
            let megabytes = limit / (1024 * 1024);
            format!("This is larger than the {megabytes} MB a content file can hold.")
        }
        None => {
            "These values are nested too deeply, or there are too many, for a content file."
                .to_owned()
        }
    };
    refusal(field_path, UNSTORABLE_RULE, message)
}

/// The size limit of model files, if `text` is over it.
pub(super) fn exceeded_model_limit(text: &str) -> Option<usize> {
    (text.len() > MAX_MODEL_YAML_BYTES).then_some(MAX_MODEL_YAML_BYTES)
}

/// Checks the text of an entry file.
pub(super) fn check_entry(entry: &Entry, text: &str) -> Result<(), StoreError> {
    let parsed = parse_entry_bytes(
        &entry.source_path,
        text.as_bytes().to_vec(),
        None,
        &entry.collection,
        &entry.site,
        None,
    );
    let too_large = match parsed {
        Ok(_) => return Ok(()),
        Err(LoaderError::InvalidEntryField { field, message, .. }) => {
            return Err(refusal(&format!("meta.{field}"), "invalid", message));
        }
        // The data has a lower limit of its own, so only the body can take a file this far.
        Err(LoaderError::FileTooLarge { limit: MAX_ENTRY_FILE_BYTES, .. }) => {
            return Err(unstorable("body_markdown", Some(MAX_ENTRY_FILE_BYTES)));
        }
        Err(LoaderError::FileTooLarge { .. }) => true,
        Err(LoaderError::Frontmatter { source, .. }) => {
            matches!(*source, CodecError::FrontmatterTooLarge { .. })
        }
        Err(_) => false,
    };
    let field = culprit(&entry.data, |yaml| {
        parse_frontmatter(&format!("---\n{yaml}---\n")).is_ok()
    });
    Err(unstorable(&field, too_large.then_some(MAX_FRONTMATTER_BYTES)))
}

/// Turns a failed parse of a global set, navigation, or page tree into a validation error.
///
/// `data` holds the fields to blame; without it, `field_path` is named.
pub(super) fn model_refusal(
    err: ModelError,
    text: &str,
    field_path: &str,
    data: Option<&IndexMap<String, FieldValue>>,
) -> StoreError {
    match err {
        ModelError::FileTooLarge { .. } | ModelError::YamlParse { .. } => {
            let field = data.map_or_else(
                || field_path.to_owned(),
                |data| culprit(data, |yaml| parse_yaml_mapping(yaml, None, "mapping").is_ok()),
            );
            unstorable(&field, exceeded_model_limit(text))
        }
        ModelError::InvalidField { field, message } if data.is_some() => {
            refusal(&format!("data.{field}"), "invalid", message)
        }
        other => StoreError::Model(other),
    }
}

/// Path of the first field that couldn't be stored even on its own, or else of the largest one.
fn culprit(data: &IndexMap<String, FieldValue>, loads: impl Fn(&str) -> bool) -> String {
    let mut largest: Option<(&str, usize)> = None;
    for (key, value) in data {
        let Ok(value) = value.to_json_value() else {
            continue;
        };
        let single = Map::from_iter([(key.clone(), value)]);
        let Ok(yaml) = serde_saphyr::to_string_with_options(
            &Value::Object(single),
            frontmatter_serializer_options(),
        ) else {
            continue;
        };
        if !loads(&yaml) {
            return format!("data.{key}");
        }
        if largest.is_none_or(|(_, size)| yaml.len() > size) {
            largest = Some((key, yaml.len()));
        }
    }
    largest.map_or_else(|| "data".to_owned(), |(key, _)| format!("data.{key}"))
}

fn refusal(field_path: &str, rule: &str, message: String) -> StoreError {
    StoreError::ValidationFailed {
        diagnostics: vec![ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Validation,
            file: String::new(),
            field_path: Some(field_path.to_owned()),
            rule: rule.to_owned(),
            expected: "Content that loads again after it is saved".to_owned(),
            actual: String::new(),
            message,
            fix_hint: "Shorten, flatten, or split the content and try again.".to_owned(),
        }],
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::models::{CollectionTree, GlobalSet, NavTree};
    use crate::schema::{BlueprintFieldEntry, Fieldset};
    use crate::store::{ContentStore, UpsertEntryInput};

    const MIB: usize = 1024 * 1024;
    const FILES: [(&str, &str); 6] = [
        ("content/collections/articles/collection.yaml", "title: Articles\nstructured: true\n"),
        ("content/collections/articles/one.md", "---\nid: a1\ntitle: One\nslug: one\nstatus: draft\n---\nHello.\n"),
        ("content/collections/articles/two.yaml", "id: a2\ntitle: Two\nslug: two\nstatus: draft\n"),
        ("content/globals/site.yaml", "title: Site\n"),
        ("content/trees/navigations/main.yaml", "title: Main\ntree: []\n"),
        ("content/trees/collections/articles.yaml", "tree:\n  - entry: a1\n"),
    ];

    async fn store() -> (TempDir, ContentStore) {
        let dir = TempDir::new().unwrap();
        for (rel, text) in FILES {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();
        (dir, store)
    }

    fn field(value: &Value) -> FieldValue {
        FieldValue::from_json_value(value).unwrap()
    }

    fn deep() -> Value {
        (0..40).fold(json!("x"), |inner, _| json!({ "a": inner }))
    }

    fn entry_input(store: &ContentStore, id: &str) -> UpsertEntryInput {
        let graph = store.load();
        let entry = &graph.entries_by_id[id];
        UpsertEntryInput {
            id: Some(id.to_owned()),
            data: entry.data.clone(),
            body_markdown: entry.body_markdown.clone(),
            ..UpsertEntryInput::new("articles", entry.slug.clone())
        }
    }

    /// Asserts that a save was refused for `field_path`, and that no file, no part of the graph, and no
    /// later load of the project noticed it.
    async fn assert_refused<T: std::fmt::Debug>(
        dir: &Path,
        store: &ContentStore,
        generation: u64,
        result: Result<T, StoreError>,
        field_path: &str,
    ) {
        match result {
            Err(StoreError::ValidationFailed { diagnostics }) => {
                assert_eq!(diagnostics[0].field_path.as_deref(), Some(field_path));
            }
            other => panic!("expected a refusal for {field_path}, got {other:?}"),
        }
        for (rel, text) in FILES {
            assert_eq!(fs::read_to_string(dir.join(rel)).unwrap(), text, "{rel}");
        }
        assert_eq!(store.load().generation, generation);
        ContentStore::open_from_disk(dir).await.expect("the project still loads");
    }

    #[tokio::test]
    async fn entries_the_loader_would_refuse_are_not_written() {
        let (dir, store) = store().await;
        let generation = store.load().generation;
        for id in ["a1", "a2"] {
            for value in [deep(), json!("a".repeat(2 * MIB + 1)), json!(vec![1; 60_000])] {
                let mut input = entry_input(&store, id);
                input.data.insert("small".to_owned(), field(&json!("fine")));
                input.data.insert("huge".to_owned(), field(&value));
                let result = store.upsert_entry(input).await;
                assert_refused(dir.path(), &store, generation, result, "data.huge").await;
            }
        }
        // Each field fits, but not all of them together: the largest one is named.
        let mut input = entry_input(&store, "a1");
        for (name, size) in [("first", MIB - 9), ("second", MIB), ("third", 200)] {
            input.data.insert(name.to_owned(), field(&json!("a".repeat(size))));
        }
        let result = store.upsert_entry(input).await;
        assert_refused(dir.path(), &store, generation, result, "data.second").await;

        let mut input = entry_input(&store, "a1");
        input.body_markdown = Some("a".repeat(4 * MIB + 1));
        let result = store.upsert_entry(input).await;
        assert_refused(dir.path(), &store, generation, result, "body_markdown").await;

        // A new entry leaves no file behind either.
        let mut input = UpsertEntryInput::new("articles", "new");
        input.data.insert("huge".to_owned(), field(&deep()));
        let result = store.upsert_entry(input).await;
        assert_refused(dir.path(), &store, generation, result, "data.huge").await;
        assert!(!dir.path().join("content/collections/articles/new.md").exists());
    }

    #[tokio::test]
    async fn globals_the_loader_would_refuse_are_not_written() {
        let (dir, store) = store().await;
        let generation = store.load().generation;
        let global = |name: &str, value: &Value| {
            let graph = store.load();
            let mut global: GlobalSet = (*graph.globals.values().next().unwrap().clone()).clone();
            global.data.insert(name.to_owned(), field(value));
            global
        };
        for value in [deep(), json!("a".repeat(MIB + 1)), json!(vec![1; 30_000])] {
            let result = store.save_global(global("huge", &value), None).await;
            assert_refused(dir.path(), &store, generation, result, "data.huge").await;
        }
        let result = store.save_global(global("title", &json!(5)), None).await;
        assert_refused(dir.path(), &store, generation, result, "data.title").await;
    }

    #[tokio::test]
    async fn navigations_and_page_trees_the_loader_would_refuse_are_not_written() {
        let (dir, store) = store().await;
        let generation = store.load().generation;
        let deep_item = (0..40).fold(json!({ "title": "End" }), |child, _| {
            json!({ "title": "Item", "children": [child] })
        });
        let many: Vec<Value> = (0..12_000).map(|i| json!({ "title": format!("N{i}") })).collect();
        for tree in [json!([deep_item]), json!(many), json!([{ "title": "a".repeat(MIB + 1) }])] {
            let graph = store.load();
            let mut nav: NavTree = (*graph.navigations.values().next().unwrap().clone()).clone();
            nav.tree = serde_json::from_value(tree).unwrap();
            let result = store.save_navigation(nav, None).await;
            assert_refused(dir.path(), &store, generation, result, "tree").await;
        }

        // Entry IDs are free text, so a few long ones are enough to fill a page tree file.
        let id = "a".repeat(MIB + 1);
        let long = UpsertEntryInput {
            id: Some(id.clone()),
            ..UpsertEntryInput::new("articles", "long")
        };
        store.upsert_entry(long).await.unwrap();
        let generation = store.load().generation;
        let mut tree: CollectionTree =
            (**store.load().tree_for("articles", "default").unwrap()).clone();
        tree.tree = serde_json::from_value(json!([{ "entry": "a1" }, { "entry": id }])).unwrap();
        let result = store.save_tree(tree, None).await;
        assert_refused(dir.path(), &store, generation, result, "tree").await;
    }

    #[tokio::test]
    async fn schemas_and_collections_already_refuse_what_they_cannot_load() {
        let (dir, store) = store().await;
        let mut collection = (*store.load().collections["articles"]).clone();
        collection.title = "a".repeat(MIB + 1);
        assert!(store.save_collection(collection, None).await.is_err());
        let fields: Vec<BlueprintFieldEntry> = (0..12_000)
            .map(|i| {
                let field = json!({ "handle": format!("f{i}"), "display": "F", "type": "text" });
                serde_json::from_value(field).unwrap()
            })
            .collect();
        let fieldset: Fieldset =
            serde_json::from_value(json!({ "handle": "many", "title": "Many", "fields": fields }))
                .unwrap();
        assert!(store.save_fieldset(fieldset, None).await.is_err());
        assert!(!dir.path().join("fieldsets/many.yaml").exists());
        ContentStore::open_from_disk(dir.path()).await.unwrap();
    }

    #[tokio::test]
    async fn content_just_under_a_limit_still_saves_and_unchanged_saves_write_nothing() {
        let (dir, store) = store().await;
        for (data, body) in [(2 * MIB - 500, 10), (10, 4 * MIB - 500)] {
            let mut input = entry_input(&store, "a1");
            input.data.insert("text".to_owned(), field(&json!("a".repeat(data))));
            input.body_markdown = Some("b".repeat(body));
            store.upsert_entry(input).await.unwrap();
            store.reload_full().await.unwrap();

            let path = dir.path().join("content/collections/articles/one.md");
            let before = fs::read(&path).unwrap();
            store.upsert_entry(entry_input(&store, "a1")).await.unwrap();
            assert!(fs::read(&path).unwrap() == before);
        }

        let mut global = (*store.load().globals.values().next().unwrap().clone()).clone();
        global.data.insert("text".to_owned(), field(&json!("a".repeat(MIB - 100))));
        store.save_global(global, None).await.unwrap();
        store.reload_full().await.unwrap();
        let path = dir.path().join("content/globals/site.yaml");
        let before = fs::read(&path).unwrap();
        let same = (*store.load().globals.values().next().unwrap().clone()).clone();
        store.save_global(same, None).await.unwrap();
        assert!(fs::read(&path).unwrap() == before);
    }
}
