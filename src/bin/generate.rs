use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::time::Instant;

use clap::Parser;
use log::info;
use rand::Rng;
use serde_json::json;

use namescreen_db::prelude::*;

const FIRST_NAMES_URL: &str = "https://raw.githubusercontent.com/Debdut/names.io/master/first_names.all.txt";
const LAST_NAMES_URL: &str = "https://raw.githubusercontent.com/Debdut/names.io/master/last_names.all.txt";

#[derive(Parser)]
#[command(name = "ns-generate", about = "Download name lists and generate a database")]
struct Args {
    /// Path to first names file (auto-downloaded if missing)
    #[arg(long)]
    first_names: Option<PathBuf>,

    /// Path to last names file (auto-downloaded if missing)
    #[arg(long)]
    last_names: Option<PathBuf>,

    #[arg(short, long)]
    output: PathBuf,

    /// Number of first+last name combinations to generate
    #[arg(long, default_value_t = 100_000)]
    total: u32,
}

fn download(url: &str, path: &PathBuf) {
    if path.exists() {
        info!("{} already exists, skipping download", path.display());
        return;
    }
    info!("Downloading {} ...", url);
    let resp = ureq::get(url).call().expect("download failed");
    let mut body = resp.into_body();
    let bytes = body.read_to_vec().expect("read response");
    fs::write(path, &bytes).expect("write file");
    info!("Saved {} ({:.1} MB)", path.display(), bytes.len() as f64 / 1e6);
}

fn read_all(path: &PathBuf) -> Vec<String> {
    let file = fs::File::open(path).expect("Cannot open file");
    let reader = BufReader::new(file);
    reader
        .lines()
        .filter_map(|l| l.ok())
        .filter(|l| !l.trim().is_empty())
        .collect()
}

fn main() {
    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var("RUST_LOG", "info");
    }
    env_logger::init();

    let args = Args::parse();
    let start = Instant::now();

    // Default paths: alongside the output db, or TEMP
    let temp_dir = std::env::temp_dir();
    let first_path = args.first_names.unwrap_or_else(|| temp_dir.join("first_names.all.txt"));
    let last_path = args.last_names.unwrap_or_else(|| temp_dir.join("last_names.all.txt"));

    // Auto-download if files don't exist
    download(FIRST_NAMES_URL, &first_path);
    download(LAST_NAMES_URL, &last_path);

    info!("Reading first names from {}...", first_path.display());
    let first_names = read_all(&first_path);
    info!("Read {} first names", first_names.len());

    info!("Reading last names from {}...", last_path.display());
    let last_names = read_all(&last_path);
    info!("Read {} last names", last_names.len());

    let possible = first_names.len() as u64 * last_names.len() as u64;
    info!("Possible combos: {} (need {})", possible, args.total);
    if possible < args.total as u64 {
        panic!(
            "Only {} combos possible from {} first x {} last names, but {} requested",
            possible, first_names.len(), last_names.len(), args.total
        );
    }

    let mut db = Database::create(&args.output).expect("Failed to create database");
    let mut total_added = 0u32;

    let mut batch_names: Vec<String> = Vec::with_capacity(10_000);
    let mut batch_metas: Vec<Option<MetadataValue>> = Vec::with_capacity(10_000);

    let flush = |db: &mut Database,
                 names: &mut Vec<String>,
                 metas: &mut Vec<Option<MetadataValue>>,
                 total: &mut u32| {
        if names.is_empty() { return; }
        let items: Vec<(&str, Option<MetadataValue>)> =
            names.iter().zip(metas.iter()).map(|(n, m)| (n.as_str(), m.clone())).collect();
        db.add_batch(&items).unwrap();
        *total += names.len() as u32;
        names.clear();
        metas.clear();
        if *total % 500_000 == 0 {
            info!("  ... {} entries added", total);
        }
    };

    info!("Adding {} first+last name combinations...", args.total);

    let mut rng = rand::thread_rng();
    let mut seen: HashSet<(usize, usize)> = HashSet::with_capacity(args.total as usize);

    while total_added < args.total {
        let fi = rng.gen_range(0..first_names.len());
        let li = rng.gen_range(0..last_names.len());
        if !seen.insert((fi, li)) { continue; }
        batch_names.push(format!("{} {}", first_names[fi], last_names[li]));
        batch_metas.push(Some(json!({
            "type": "full",
            "first": first_names[fi],
            "last": last_names[li]
        })));
        if batch_names.len() >= 10_000 {
            flush(&mut db, &mut batch_names, &mut batch_metas, &mut total_added);
        }
    }
    flush(&mut db, &mut batch_names, &mut batch_metas, &mut total_added);

    info!("Total added: {}, saving database...", total_added);
    let save_start = Instant::now();
    db.save().expect("Failed to save database");
    info!("Save took {:.2}s", save_start.elapsed().as_secs_f64());
    info!("Database saved to {:?}", args.output);
    info!("Elapsed: {:.2}s", start.elapsed().as_secs_f64());
}
