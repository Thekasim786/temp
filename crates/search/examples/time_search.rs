//! Times a folder search: `cargo run --release -p search --example time_search -- FOLDER
//! TEXT [RUNS]`. Prints the milliseconds of each run, the matches and the files read.
//! `bench/search.py` compares it with ripgrep.

use std::path::Path;
use std::time::Instant;

use search::{Limits, Matcher, Options, search_folder_collect};

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [folder, text, rest @ ..] = args.as_slice() else {
        return Err("usage: time_search FOLDER TEXT [RUNS]".into());
    };
    let runs = match rest.first() {
        Some(runs) => runs.parse().map_err(|_| "RUNS is not a number")?,
        None => 1,
    };
    let limits = Limits {
        max_matches: usize::MAX,
        max_matches_per_file: usize::MAX,
        max_file_size: u64::MAX,
    };
    for _ in 0..runs {
        let began = Instant::now();
        // As in the app: the pattern is compiled for each search.
        let matcher = Matcher::new(text, Options::default())?;
        let (_, summary) = search_folder_collect(Path::new(folder), &matcher, None, limits);
        println!(
            "{:.2} {} {}",
            began.elapsed().as_secs_f64() * 1000.,
            summary.matches,
            summary.files_searched
        );
    }
    Ok(())
}
