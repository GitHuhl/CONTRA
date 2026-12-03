//! Scans library roots as the browser does and prints each library with its
//! instrument count, then the scan's time, cold and with the cache.
//! `cargo run --release -p contra-host --example library -- <root>...`

use std::time::Instant;

use contra_library::{Cache, Progress, Root};

fn main() {
    let roots: Vec<Root> = std::env::args_os()
        .skip(1)
        .map(|p| Root {
            path: p.into(),
            single: false,
            auto: false,
        })
        .collect();
    let mut cache = Cache::default();
    for pass in ["cold", "cached"] {
        let start = Instant::now();
        let none = |_: &std::path::Path| Err("Kontakt libraries have no banks".to_owned());
        let Some(catalog) = contra_library::scan(&roots, &Progress::default(), &mut cache, &none)
        else {
            return;
        };
        let ms = start.elapsed().as_secs_f64() * 1e3;
        if pass == "cold" {
            for l in &catalog.libraries {
                let art = l
                    .art
                    .first()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                println!(
                    "{:40} {:24} {:5} presets {:3} multis  {art}",
                    l.name,
                    l.vendor,
                    l.presets.len(),
                    l.multis
                );
            }
            for issue in &catalog.issues {
                println!("issue {}: {}", issue.path.display(), issue.reason);
            }
            for root in &catalog.roots {
                println!("root {}: {}", root.path.display(), root.summary());
            }
        }
        println!(
            "{pass}: {} libraries in {ms:.1} ms ({} files read)",
            catalog.libraries.len(),
            cache.reads
        );
        cache.reads = 0;
    }
}
