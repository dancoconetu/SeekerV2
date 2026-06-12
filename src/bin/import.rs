use std::path::PathBuf;

use clap::Parser;
use log::info;
use serde_json::Value;

use namescreen_db::prelude::*;

#[derive(Parser)]
#[command(name = "ns-import", about = "Build a namescreen database from CSV")]
struct Args {
    #[arg(short, long)]
    input: PathBuf,

    #[arg(short, long)]
    output: PathBuf,

    #[arg(long, default_value = "0")]
    name_col: usize,

    #[arg(long, default_value_t = String::new())]
    json_col: String,

    #[arg(long, default_value_t = 3)]
    ngram_size: u32,

    #[arg(short, long)]
    verbose: bool,
}

fn main() {
    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var("RUST_LOG", "info");
    }
    env_logger::init();

    let args = Args::parse();

    let mut db = Database::create(&args.output).expect("Failed to create database");

    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_path(&args.input)
        .expect("Failed to open input CSV");

    let json_col_idx: Option<usize> = if args.json_col.is_empty() {
        None
    } else {
        Some(args.json_col.parse().expect("json_col must be a number"))
    };

    let mut batch: Vec<(String, Option<Value>)> = Vec::new();
    let mut count = 0u32;

    for result in rdr.records() {
        let record = result.expect("Failed to read CSV record");

        let name = record.get(args.name_col)
            .unwrap_or("")
            .to_string();

        if name.is_empty() {
            continue;
        }

        let metadata: Option<Value> = json_col_idx
            .and_then(|idx| record.get(idx))
            .and_then(|s| serde_json::from_str(s).ok());

        batch.push((name, metadata));
        count += 1;

        if batch.len() >= 10_000 {
            let items: Vec<(&str, Option<Value>)> = batch.iter()
                .map(|(n, m)| (n.as_str(), m.clone()))
                .collect();
            db.add_batch(&items).expect("Failed to add batch");
            info!("Imported {} entries...", count);
            batch.clear();
        }
    }

    if !batch.is_empty() {
        let items: Vec<(&str, Option<Value>)> = batch.iter()
            .map(|(n, m)| (n.as_str(), m.clone()))
            .collect();
        db.add_batch(&items).expect("Failed to add final batch");
    }

    info!("Total entries: {}, saving...", count);
    db.save().expect("Failed to save database");
    info!("Database saved to {:?}", args.output);
}
