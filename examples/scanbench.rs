//! Measures a scan.
//!
//! ```text
//! cargo run --release --no-default-features --example scanbench -- <path> [--threads N] [--no-mft] [--owners]
//! ```

use spaceforge::scan::{scan, Method, Progress, ScanOptions};
use spaceforge::tree::ROOT;
use spaceforge::util::{fmt_count, fmt_duration_ms, fmt_size};

fn main() {
    let mut path = None;
    let mut opts = ScanOptions::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--threads" => {
                opts.threads = args.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            }
            "--no-mft" => opts.use_mft = false,
            "--owners" => opts.owners = true,
            _ => path = Some(arg),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: scanbench <path> [--threads N] [--no-mft] [--owners]");
        std::process::exit(2);
    };
    let progress = Progress::default();
    let out = match scan(&path, &opts, &progress) {
        Ok(out) => out,
        Err(e) => {
            eprintln!("scan failed: {e}");
            std::process::exit(1);
        }
    };
    let total = out.tree.node(ROOT);
    let secs = (out.elapsed_ms.max(1)) as f64 / 1000.0;
    let method = match out.method {
        Method::Mft => "MFT (direct)",
        Method::Walk => "walk",
    };
    let threads = match (out.method, opts.threads) {
        (Method::Walk, 0) => spaceforge::scan::walk::default_threads(),
        (_, n) => n,
    };
    println!("method        {method}");
    println!("threads       {threads}");
    println!("note          {}", out.note);
    println!("files         {}", fmt_count(total.files as u64));
    println!("folders       {}", fmt_count(total.dirs as u64));
    println!(
        "logical       {} ({} bytes)",
        fmt_size(total.size),
        fmt_count(total.size)
    );
    println!(
        "on disk       {} ({} bytes)",
        fmt_size(total.alloc),
        fmt_count(total.alloc)
    );
    println!("denied        {}", fmt_count(out.denied as u64));
    println!("owners        {}", out.tree.owner_count() - 1);
    println!("elapsed       {}", fmt_duration_ms(out.elapsed_ms));
    println!(
        "files/second  {}",
        fmt_count((total.files as f64 / secs) as u64)
    );
    println!(
        "items/second  {}",
        fmt_count(((total.files + total.dirs) as f64 / secs) as u64)
    );
    println!(
        "tree memory   {} for {} nodes",
        fmt_size(out.tree.memory_bytes() as u64),
        fmt_count(out.tree.len() as u64)
    );
}
