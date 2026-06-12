use namescreen_db::prelude::*;
use serde_json::json;

fn main() {
    // ─────────────────────────────────────────────
    // 1. BUILD: Create database, add names + metadata
    // ─────────────────────────────────────────────
    let mut db = Database::create("./demo_db").expect("create");

    db.add("John A. Smith", Some(json!({"type":"PEP","country":"US"}))).unwrap();
    db.add("Jonathan Smith", Some(json!({"type":"PEP","country":"UK"}))).unwrap();
    db.add("Jane Doe", Some(json!({"type":"SANCTION","country":"IR"}))).unwrap();
    db.add("Acme Corporation Ltd", Some(json!({"type":"ENTITY","sector":"energy"}))).unwrap();
    db.add("Robert Johnson III", None).unwrap();
    db.add("Bob's Trading Co.", Some(json!({"type":"ENTITY"}))).unwrap();
    db.add("Global Trade Inc", Some(json!({"type":"ENTITY"}))).unwrap();

    db.save().expect("save");
    println!("Built database with {} entries.", db.num_entries());

    // ─────────────────────────────────────────────
    // 2. REOPEN (simulates app restart — instant)
    // ─────────────────────────────────────────────
    let db = Database::open("./demo_db").expect("open");
    let s = db.search().expect("search");

    println!("\n── EXACT MATCH ──");
    match s.exact("John A. Smith").unwrap() {
        Some(r) => println!("FOUND: [{}] {}  meta: {:?}", r.id, r.name, r.metadata),
        None => println!("Not found"),
    }

    println!("\n── FUZZY MATCH (cosine α=0.6) ──");
    let results = s.fuzzy("Jon Smith", 0.6, Measure::Cosine).unwrap();
    for r in &results {
        println!("  {:.4}  [{}] {}", r.score, r.record.id, r.record.name);
    }

    println!("\n── FUZZY MATCH (jaccard α=0.5) ──");
    let results = s.fuzzy("Global Trade", 0.5, Measure::Jaccard).unwrap();
    for r in &results {
        println!("  {:.4}  [{}] {}", r.score, r.record.id, r.record.name);
    }

    println!("\n── REVERSE CONTAINS (entries containing 'John') ──");
    let results = s.contains("John").unwrap();
    for r in &results {
        println!("  [{}] {}", r.id, r.name);
    }

    println!("\n── FORWARD CONTAINS (entries found in text) ──");
    let results = s.in_text("Mr. John A. Smith Jr. works with Jane Doe at Acme Corporation Ltd").unwrap();
    for r in &results {
        println!("  [{}] {}", r.id, r.name);
    }

    // Cleanup
    std::fs::remove_dir_all("./demo_db").ok();
    println!("\nDone.");
}
