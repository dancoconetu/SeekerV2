use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use clap::Parser;

use namescreen_db::prelude::*;

#[derive(Parser)]
#[command(name = "namescreen-query", about = "Query a namescreen database")]
struct Args {
    #[arg(short, long)]
    db: PathBuf,

    #[arg(short, long)]
    exact: Option<String>,

    #[arg(short, long)]
    fuzzy: Option<String>,

    #[arg(long)]
    threshold: Option<f64>,

    #[arg(long)]
    measure: Option<String>,

    #[arg(short = 'c', long)]
    contains: Option<String>,

    #[arg(short = 't', long)]
    in_text: Option<String>,

    #[arg(short = 'F', long)]
    fuzzy_in_text: Option<String>,

    #[arg(long, default_value_t = 3)]
    max_phrase: usize,

    #[arg(short = 'i', long)]
    interactive: bool,
}

fn main() {
    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var("RUST_LOG", "warn");
    }
    env_logger::init();

    let args = Args::parse();
    let db = Database::open(&args.db).expect("Failed to open database");
    let searcher = db.search().expect("Failed to create searcher");

    if args.interactive {
        interactive_mode(searcher);
    } else {
        one_shot_mode(searcher, &args);
    }
}

fn one_shot_mode(searcher: Searcher<'_>, args: &Args) {
    if let Some(query) = &args.exact {
        let start = Instant::now();
        match searcher.exact(query) {
            Ok(Some(record)) => {
                let t = start.elapsed();
                println!("[EXACT] Found ({t:.2?}):");
                print_record(&record);
            }
            Ok(None) => {
                let t = start.elapsed();
                println!("[EXACT] Not found ({t:.2?})");
            }
            Err(e) => eprintln!("Error: {}", e),
        }
    }

    if let Some(query) = &args.fuzzy {
        let alpha = args.threshold.unwrap_or(0.7);
        let measure = args.measure.as_deref()
            .and_then(Measure::from_str)
            .unwrap_or(Measure::Cosine);
        let start = Instant::now();
        match searcher.fuzzy(query, alpha, measure) {
            Ok(results) => {
                let t = start.elapsed();
                println!("[FUZZY] {} results (α={}, {:?}) ({t:.2?}):", results.len(), alpha, measure);
                for r in &results {
                    println!("  {:.4}  {}", r.score, r.record.name);
                }
            }
            Err(e) => eprintln!("Error: {}", e),
        }
    }

    if let Some(query) = &args.contains {
        let start = Instant::now();
        match searcher.contains(query) {
            Ok(records) => {
                let t = start.elapsed();
                println!("[CONTAINS] {} results ({t:.2?}):", records.len());
                for r in &records {
                    print_record(r);
                }
            }
            Err(e) => eprintln!("Error: {}", e),
        }
    }

    if let Some(text) = &args.in_text {
        let start = Instant::now();
        match searcher.in_text(text) {
            Ok(records) => {
                let t = start.elapsed();
                println!("[IN_TEXT] {} results ({t:.2?}):", records.len());
                for r in &records {
                    print_record(r);
                }
            }
            Err(e) => eprintln!("Error: {}", e),
        }
    }

    if let Some(text) = &args.fuzzy_in_text {
        let alpha = args.threshold.unwrap_or(0.7);
        let measure = args.measure.as_deref()
            .and_then(Measure::from_str)
            .unwrap_or(Measure::Cosine);
        let max_phrase = args.max_phrase.max(1);
        let start = Instant::now();
        match searcher.fuzzy_in_text(text, alpha, measure, max_phrase) {
            Ok(results) => {
                let t = start.elapsed();
                println!("[FUZZY_IN_TEXT] {} results (α={}, {:?}, max_phrase={}) ({t:.2?}):",
                    results.len(), alpha, measure, max_phrase);
                for r in &results {
                    println!("  {:.4}  {}", r.score, r.record.name);
                }
            }
            Err(e) => eprintln!("Error: {}", e),
        }
    }
}

fn interactive_mode(searcher: Searcher<'_>) {
    println!("Interactive query mode. Commands:");
    println!("  exact <name>");
    println!("  fuzzy <name> [threshold=0.7]");
    println!("  contains <substring>");
    println!("  in-text <text>");
    println!("  fuzzy-in-text <text> [threshold=0.7]");
    println!("  help");
    println!("  quit");
    println!();

    let stdin = io::stdin();
    let mut stdout = io::stdout();

    loop {
        print!("> ");
        stdout.flush().unwrap();

        let mut line = String::new();
        if stdin.lock().read_line(&mut line).unwrap() == 0 {
            break;
        }
        let line = line.trim();
        if line.is_empty() { continue; }

        let parts: Vec<&str> = line.splitn(4, ' ').collect();
        let command = parts[0].to_lowercase();

        match command.as_str() {
            "quit" | "exit" => break,
            "help" => {
                println!("Commands:");
                println!("  exact <name>");
                println!("  fuzzy <name> [threshold]");
                println!("  contains <substring>");
                println!("  in-text <text>");
                println!("  fuzzy-in-text <text> [threshold]");
                println!("  quit");
            }
            "exact" => {
                if parts.len() < 2 { println!("Usage: exact <name>"); continue; }
                let query = line.splitn(2, ' ').nth(1).unwrap_or("");
                let start = Instant::now();
                match searcher.exact(query) {
                    Ok(Some(r)) => { println!("Found ({:.2?}):", start.elapsed()); print_record(&r); }
                    Ok(None) => println!("Not found ({:.2?})", start.elapsed()),
                    Err(e) => eprintln!("Error: {}", e),
                }
            }
            "fuzzy" => {
                if parts.len() < 2 { println!("Usage: fuzzy <name> [threshold]"); continue; }
                let rest = line.splitn(2, ' ').nth(1).unwrap_or("");
                let tokens: Vec<&str> = rest.rsplitn(2, ' ').collect();
                // tokens[0] = last word, tokens[1] = everything before (if any)
                let (query, alpha) = if let Ok(t) = tokens[0].parse::<f64>() {
                    let q = if tokens.len() > 1 { tokens[1].trim_end() } else { "" };
                    (q, t)
                } else {
                    (rest, 0.7)
                };
                let start = Instant::now();
                match searcher.fuzzy(query, alpha, Measure::Cosine) {
                    Ok(results) => {
                        println!("{} results ({:.2?}):", results.len(), start.elapsed());
                        for r in &results {
                            println!("  {:.4}  {}", r.score, r.record.name);
                        }
                    }
                    Err(e) => eprintln!("Error: {}", e),
                }
            }
            "contains" => {
                if parts.len() < 2 { println!("Usage: contains <substring>"); continue; }
                let query = line.splitn(2, ' ').nth(1).unwrap_or("");
                let start = Instant::now();
                match searcher.contains(query) {
                    Ok(records) => {
                        println!("{} results ({:.2?}):", records.len(), start.elapsed());
                        for r in &records { print_record(r); }
                    }
                    Err(e) => eprintln!("Error: {}", e),
                }
            }
            "in-text" | "intext" => {
                if parts.len() < 2 { println!("Usage: in-text <text>"); continue; }
                let text = line.splitn(2, ' ').nth(1).unwrap_or("");
                let start = Instant::now();
                match searcher.in_text(text) {
                    Ok(records) => {
                        println!("{} results ({:.2?}):", records.len(), start.elapsed());
                        for r in &records { print_record(r); }
                    }
                    Err(e) => eprintln!("Error: {}", e),
                }
            }
            "fuzzy-in-text" | "fuzzyintext" => {
                if parts.len() < 2 { println!("Usage: fuzzy-in-text <text> [threshold]"); continue; }
                let rest = line.splitn(2, ' ').nth(1).unwrap_or("");
                let tokens: Vec<&str> = rest.rsplitn(2, ' ').collect();
                let (qtext, alpha) = if let Ok(t) = tokens[0].parse::<f64>() {
                    let t2 = if tokens.len() > 1 { tokens[1].trim_end() } else { "" };
                    (t2, t)
                } else {
                    (rest, 0.7)
                };
                let start = Instant::now();
                match searcher.fuzzy_in_text(qtext, alpha, Measure::Cosine, 3) {
                    Ok(results) => {
                        println!("{} results ({:.2?}):", results.len(), start.elapsed());
                        for r in &results {
                            println!("  {:.4}  {}", r.score, r.record.name);
                        }
                    }
                    Err(e) => eprintln!("Error: {}", e),
                }
            }
            _ => {
                println!("Unknown command: {}", command);
                println!("Try: help");
            }
        }
    }
}

fn print_record(r: &Record) {
    print!("  [{}] {}", r.id, r.name);
    if let Some(ref meta) = r.metadata {
        print!("  {}", serde_json::to_string(meta).unwrap_or_default());
    }
    println!();
}
