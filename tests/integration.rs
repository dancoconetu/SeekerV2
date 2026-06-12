use std::path::Path;

use namescreen_db::prelude::*;
use serde_json::json;

fn setup_db(path: &Path) -> Database {
    let mut db = Database::create(path).unwrap();
    db.add("John Smith", Some(json!({"type": "PEP", "id": 1}))).unwrap();
    db.add("Jane Doe", Some(json!({"type": "SANCTION", "id": 2}))).unwrap();
    db.add("Robert Johnson", Some(json!({"type": "PEP", "id": 3}))).unwrap();
    db.add("Acme Corporation", Some(json!({"type": "ENTITY", "id": 4}))).unwrap();
    db.add("Global Trade Ltd", None).unwrap();
    db.add("Johnny Walker", Some(json!({"type": "PEP", "id": 5}))).unwrap();
    db.save().unwrap();
    db
}

#[test]
fn test_full_exact_match() {
    let dir = tempfile::tempdir().unwrap();
    setup_db(dir.path());

    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let result = searcher.exact("John Smith").unwrap();
    assert!(result.is_some());
    assert_eq!(result.unwrap().name, "John Smith");

    let result = searcher.exact("Nonexistent").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_full_fuzzy_match() {
    let dir = tempfile::tempdir().unwrap();
    setup_db(dir.path());

    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // Cosine similarity 0.6 should find "John Smith" when querying "Jon Smith"
    let results = searcher.fuzzy("Jon Smith", 0.6, Measure::Cosine).unwrap();
    assert!(results.iter().any(|r| r.record.name == "John Smith"),
        "Expected 'John Smith' in fuzzy results for 'Jon Smith', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());

    // Exact match at threshold 1.0
    let results = searcher.fuzzy("John Smith", 1.0, Measure::Cosine).unwrap();
    assert!(results.iter().any(|r| r.record.name == "John Smith"));

    // Low threshold should find related entries
    let results = searcher.fuzzy("John", 0.3, Measure::Cosine).unwrap();
    assert!(results.len() >= 2, "Expected at least 2 results for 'John' at 0.3, got {}", results.len());
}

#[test]
fn test_full_reverse_contains() {
    let dir = tempfile::tempdir().unwrap();
    setup_db(dir.path());

    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let results = searcher.contains("John").unwrap();
    assert!(results.iter().any(|r| r.name == "John Smith"),
        "Expected 'John Smith' in contains results for 'John'");
    assert!(results.iter().any(|r| r.name == "Johnny Walker"),
        "Expected 'Johnny Walker' in contains results for 'John'");

    // Short query (1 char) should still work via fallback
    let results = searcher.contains("o").unwrap();
    assert!(results.len() >= 4);

    // Non-matching query
    let results = searcher.contains("xyzxyz").unwrap();
    assert!(results.is_empty());
}

#[test]
fn test_full_forward_contains() {
    let dir = tempfile::tempdir().unwrap();
    setup_db(dir.path());

    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let results = searcher.in_text("Hello John Smith Jr.").unwrap();
    assert!(results.iter().any(|r| r.name == "John Smith"));

    // Multiple matches
    let results = searcher.in_text("John Smith works with Jane Doe").unwrap();
    assert!(results.iter().any(|r| r.name == "John Smith"));
    assert!(results.iter().any(|r| r.name == "Jane Doe"));
}

#[test]
fn test_metadata_retrieval() {
    let dir = tempfile::tempdir().unwrap();
    setup_db(dir.path());

    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let record = searcher.exact("John Smith").unwrap().unwrap();
    let meta = record.metadata.as_ref().unwrap();
    assert_eq!(meta["type"], "PEP");
    assert_eq!(meta["id"], 1);

    // Entry without metadata
    let record = searcher.exact("Global Trade Ltd").unwrap().unwrap();
    assert!(record.metadata.is_none() || record.metadata.as_ref().unwrap().is_null());
}

#[test]
fn test_search_result_ordering() {
    let dir = tempfile::tempdir().unwrap();
    setup_db(dir.path());

    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let results = searcher.fuzzy("John Smith", 0.5, Measure::Cosine).unwrap();
    if results.len() >= 2 {
        for i in 0..results.len() - 1 {
            assert!(results[i].score >= results[i + 1].score,
                "Results should be sorted by descending score");
        }
    }
}

#[test]
fn test_score_range() {
    let dir = tempfile::tempdir().unwrap();
    setup_db(dir.path());

    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let results = searcher.fuzzy("John Smith", 0.0, Measure::Cosine).unwrap();
    for r in &results {
        assert!(r.score >= 0.0 && r.score <= 1.0,
            "Score {} out of range for {}", r.score, r.record.name);
    }
}

#[test]
fn test_batch_add() {
    let dir = tempfile::tempdir().unwrap();

    let mut db = Database::create(dir.path()).unwrap();
    let names: Vec<String> = (0..100).map(|i| format!("Person {}", i)).collect();
    let metas: Vec<serde_json::Value> = (0..100).map(|i| json!({"index": i})).collect();
    let items: Vec<(&str, Option<serde_json::Value>)> = names.iter()
        .zip(metas.iter())
        .map(|(n, m)| (n.as_str(), Some(m.clone())))
        .collect();
    db.add_batch(&items).unwrap();
    db.save().unwrap();

    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    for i in 0..100 {
        let name = format!("Person {}", i);
        let result = searcher.exact(&name).unwrap();
        assert!(result.is_some(), "Should find {}", name);
    }
}

#[test]
fn test_save_and_reopen_multiple_times() {
    let dir = tempfile::tempdir().unwrap();

    let mut db = Database::create(dir.path()).unwrap();
    db.add("Test Name", None).unwrap();
    db.save().unwrap();

    let db = Database::open(dir.path()).unwrap();
    let found = db.search().unwrap().exact("Test Name").unwrap();
    assert!(found.is_some());
    assert_eq!(db.num_entries(), 1);
}

// ── fuzzy_in_text tests ─────────────────────────────────────────────────

fn setup_fuzzy_in_text_db(path: &std::path::Path) -> Database {
    let mut db = Database::create(path).unwrap();
    // Exact names that should be found
    db.add("ruben abaja", None).unwrap();
    db.add("richard miller", None).unwrap();
    db.add("jane doe", None).unwrap();
    db.add("john smith", None).unwrap();
    db.add("robert johnson", None).unwrap();
    db.add("acme corporation", None).unwrap();
    db.add("global trade ltd", None).unwrap();
    // Names with unusual characters
    db.add("l'oreal paris", None).unwrap();
    db.add("santa clara valley", None).unwrap();
    db.save().unwrap();
    db
}

#[test]
fn test_fuzzy_in_text_exact_match_surrounded() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // Name surrounded by random text
    let results = searcher.fuzzy_in_text(
        "Hello there, ruben abaja was seen yesterday",
        0.7, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "ruben abaja"),
        "Should find ruben abaja in text, got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}

#[test]
fn test_fuzzy_in_text_misspelled_name() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // "Ricahrd miller" is a misspelling of "richard miller"
    let results = searcher.fuzzy_in_text(
        "Ricahrd miller signed the document",
        0.6, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "richard miller"),
        "Expected 'richard miller' for text 'Ricahrd miller', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}

#[test]
fn test_fuzzy_in_text_case_insensitive() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // Mixed case in the text
    let results = searcher.fuzzy_in_text(
        "John Smith and Jane Doe are working",
        0.7, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "john smith"),
        "Expected 'john smith' for text 'John Smith', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
    assert!(results.iter().any(|r| r.record.name == "jane doe"),
        "Expected 'jane doe', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}

#[test]
fn test_fuzzy_in_text_all_upper_case() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // ALL CAPS text
    let results = searcher.fuzzy_in_text(
        "CONTACT RUBEN ABAJA FOR DETAILS",
        0.7, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "ruben abaja"),
        "Expected 'ruben abaja' for ALL CAPS text");
}

#[test]
fn test_fuzzy_in_text_no_match_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // Completely unrelated text
    let results = searcher.fuzzy_in_text(
        "The quick brown fox jumps over the lazy dog",
        0.7, Measure::Cosine, 3).unwrap();
    assert!(results.is_empty(),
        "Expected no results for unrelated text, got {}: {:?}",
        results.len(), results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}

#[test]
fn test_fuzzy_in_text_single_word_match() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // Single-word name matching at a threshold low enough for short queries
    // "john" has 2 trigrams, "john smith" has 8 → max cosine = 2/√(2·8) = 0.5
    let results = searcher.fuzzy_in_text(
        "Please contact john for more info",
        0.4, Measure::Cosine, 3).unwrap();
    assert!(!results.is_empty(), "Should find something for 'john' at 0.4");
}

#[test]
fn test_fuzzy_in_text_multiple_matches() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // Text with multiple known names
    let results = searcher.fuzzy_in_text(
        "John Smith works at Acme Corporation",
        0.7, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "john smith"),
        "Should find 'john smith', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
    assert!(results.iter().any(|r| r.record.name == "acme corporation"),
        "Should find 'acme corporation', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}

#[test]
fn test_fuzzy_in_text_low_threshold_catches_distant_match() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // "rob johns" should match "robert johnson" at low threshold
    let results = searcher.fuzzy_in_text(
        "rob johns is here",
        0.4, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "robert johnson"),
        "Expected 'robert johnson' for 'rob johns' at threshold 0.4, got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}

#[test]
fn test_fuzzy_in_text_high_threshold_only_exact() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // At threshold 1.0 only exact matches should pass
    let results = searcher.fuzzy_in_text(
        "I saw ruben abaja leaving the building",
        1.0, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "ruben abaja"),
        "Should find exact 'ruben abaja' at threshold 1.0");
    // Misspelling should NOT match at 1.0
    let results_strict = searcher.fuzzy_in_text(
        "I saw ruben abaj leaving",
        1.0, Measure::Cosine, 3).unwrap();
    assert!(results_strict.is_empty(),
        "Misspelling should not match at threshold 1.0");
}

#[test]
fn test_fuzzy_in_text_name_within_longer_text() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let text = "According to police reports, richard miller was last seen \
                 near the waterfront district on the evening of March 15th. \
                 Witnesses described john smith as a person of interest.";
    let results = searcher.fuzzy_in_text(text, 0.7, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "richard miller"),
        "Should find 'richard miller' in long text");
    assert!(results.iter().any(|r| r.record.name == "john smith"),
        "Should find 'john smith' in long text");
}

#[test]
fn test_fuzzy_in_text_apostrophe_name() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let results = searcher.fuzzy_in_text(
        "I bought from l'oreal paris",
        0.7, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "l'oreal paris"),
        "Should find 'l'oreal paris', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}

#[test]
fn test_fuzzy_in_text_three_word_name() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    let results = searcher.fuzzy_in_text(
        "The company santa clara valley is located in California",
        0.7, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "santa clara valley"),
        "Should find 3-word 'santa clara valley', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}

#[test]
fn test_fuzzy_in_text_no_phrase_matches_still_finds_single_words() {
    let dir = tempfile::tempdir().unwrap();
    setup_fuzzy_in_text_db(dir.path());
    let db = Database::open(dir.path()).unwrap();
    let searcher = db.search().unwrap();

    // "global" is not in the DB alone, but "smith" is part of "john smith"
    let results = searcher.fuzzy_in_text(
        "global partner smith consulting",
        0.5, Measure::Cosine, 3).unwrap();
    assert!(results.iter().any(|r| r.record.name == "global trade ltd"),
        "Should find 'global trade ltd' from 'global', got: {:?}",
        results.iter().map(|r| &r.record.name).collect::<Vec<_>>());
}
