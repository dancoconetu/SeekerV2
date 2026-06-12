use std::fs;
use std::path::Path;
use std::time::Instant;
use namescreen_db::prelude::*;

fn pick<'a>(names: &[&'a str], idx: usize) -> &'a str {
    names[idx % names.len()]
}

fn percentile(timings: &[f64], pct: usize) -> f64 {
    if timings.is_empty() { return 0.0; }
    let mut sorted = timings.to_vec();
    sorted.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap());
    let i = ((sorted.len() - 1) * pct / 100).min(sorted.len() - 1);
    sorted[i]
}

fn main() {
    let db_path = Path::new("D:\\Code\\SeekerV2\\names_db_50k");
    let db = Database::open(db_path).expect("open db");
    let searcher = db.search().expect("search");

    let content = fs::read_to_string("D:\\Code\\SeekerV2\\bench_names_50k.txt").expect("read names");
    let names: Vec<&str> = content.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() { return None; }
            let name = line.split("  {").next().unwrap_or(line).trim();
            if name.is_empty() { None } else { Some(name) }
        })
        .collect();
    eprintln!("Loaded {} names", names.len());

    let runs = 100;

    macro_rules! bench {
        ($name:expr, $n:expr, $body:expr) => {{
            let mut timings: Vec<f64> = Vec::with_capacity($n);
            for i in 0..$n {
                let _ = pick(&names, i);
                let start = Instant::now();
                let _result = $body;
                let elapsed = start.elapsed().as_secs_f64() * 1000.0;
                timings.push(elapsed);
            }
            let p50 = percentile(&timings, 50);
            let p90 = percentile(&timings, 90);
            let p99 = percentile(&timings, 99);
            if p50 < 0.001 {
                println!("{:<35} {:>4} {:>8.1}µs {:>8.1}µs {:>8.1}µs",
                    $name, timings.len(), p50*1000.0, p90*1000.0, p99*1000.0);
            } else {
                println!("{:<35} {:>4} {:>8.3} {:>8.3} {:>8.3}",
                    $name, timings.len(), p50, p90, p99);
            }
        }};
    }

    println!("{:<35} {:>4} {:>10} {:>10} {:>10}", "Query Type", "Count", "P50", "P90", "P99");
    println!("{}", "-".repeat(73));
    println!("{:>73}", "(all values in ms unless marked µs)");

    bench!("exact-hit", runs, { searcher.exact(pick(&names, 0)) });
    bench!("exact-miss", runs, { searcher.exact("zzz_nonexistent") });

    for alpha in [0.3, 0.5, 0.7, 0.9] {
        let key = format!("fuzzy-a{}", alpha);
        bench!(&key, runs, { searcher.fuzzy(pick(&names, 0), alpha, Measure::Cosine) });
    }

    for len in [2usize, 3, 5] {
        let key = format!("contains-l{}", len);
        bench!(&key, runs, {
            let n = pick(&names, 0);
            let sub = if n.len() > len {
                let start = 3usize.min(n.len().saturating_sub(len));
                &n[start..start + len]
            } else { n };
            searcher.contains(sub)
        });
    }

    bench!("in-text-2names", runs, {
        let n1 = pick(&names, 0);
        let n2 = pick(&names, 1);
        searcher.in_text(&format!("Hello {} and {} were seen at the market yesterday", n1, n2))
    });

    bench!("in-text-1name", runs, {
        let n1 = pick(&names, 0);
        searcher.in_text(&format!("According to reports, {} is a person of interest", n1))
    });

    for alpha in [0.3, 0.5, 0.7] {
        let key = format!("fuzzy-in-text-a{}", alpha);
        bench!(&key, runs, {
            let n1 = pick(&names, 0);
            searcher.fuzzy_in_text(
                &format!("I think {} was the person who signed the document yesterday", n1),
                alpha, Measure::Cosine, 3)
        });
    }
}
