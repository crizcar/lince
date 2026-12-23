//! Scan every fixed NTFS volume, report memory and search timings, then
//! show live USN journal changes for 15 seconds.
//!
//! Needs an elevated shell:
//! `cargo run --release -p lince-source-files --example scan`
//!
//! With `--cache <folder>` the index is saved there when the scan ends and
//! when this example stops, and loaded at the next run: run it twice to
//! compare the time to `ready` of a scan and of a start from the cache.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use lince_core::{Cancel, Query, Source};
use lince_source_files::{FileIndexOptions, FileSource, IndexEvent};

/// (current, peak) private bytes of this process.
#[cfg(windows)]
fn private_bytes_and_peak() -> (usize, usize) {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: `c` is a properly sized PROCESS_MEMORY_COUNTERS_EX, which starts
    // with the PROCESS_MEMORY_COUNTERS layout the API writes into.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        )
    };
    if ok.is_ok() {
        // PeakPagefileUsage is the peak commit charge, i.e. peak private bytes.
        (c.PrivateUsage, c.PeakPagefileUsage)
    } else {
        (0, 0)
    }
}

#[cfg(not(windows))]
fn private_bytes_and_peak() -> (usize, usize) {
    (0, 0)
}

fn private_bytes() -> usize {
    private_bytes_and_peak().0
}

fn mib(b: usize) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

fn main() {
    println!("private bytes at start: {:.1} MiB", mib(private_bytes()));
    let args: Vec<String> = std::env::args().collect();
    let cache_dir = args
        .iter()
        .position(|a| a == "--cache")
        .and_then(|i| args.get(i + 1))
        .map(std::path::PathBuf::from);
    let opts = FileIndexOptions {
        cache_dir,
        ..FileIndexOptions::default()
    };
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    let src = FileSource::start(opts, move |e| {
        let _ = tx.send(e);
    });
    loop {
        match rx.recv_timeout(Duration::from_secs(900)) {
            Ok(IndexEvent::Started) => println!("indexing..."),
            Ok(IndexEvent::Progress {
                volume,
                done,
                total,
            }) => println!("  {volume}: {done}/{total} records"),
            Ok(IndexEvent::Error(e)) => println!("error: {e}"),
            Ok(IndexEvent::Stale { volume }) => {
                println!("  {volume}: no USN journal, live updates off")
            }
            Ok(IndexEvent::Ready {
                entries,
                elapsed_ms,
            }) => {
                println!(
                    "ready: {entries} entries in {elapsed_ms} ms ({:.0} ms since start)",
                    started.elapsed().as_secs_f64() * 1000.0
                );
                break;
            }
            Err(_) => {
                println!("no Ready event after 15 minutes, giving up");
                return;
            }
        }
    }

    for v in src.volume_stats() {
        println!(
            "  {}  {:>9} entries  scan {:>6} ms  index {:>6.1} MiB",
            v.root,
            v.entries,
            v.scan_ms,
            mib(v.approx_bytes)
        );
        for line in v.memory.to_string().lines() {
            println!("      {line}");
        }
    }
    let st = src.stats();
    let per = if st.entries > 0 {
        st.approx_bytes as f64 / st.entries as f64
    } else {
        0.0
    };
    println!(
        "total: {} entries, index ~{:.1} MiB ({per:.1} B/entry), process private bytes {:.1} MiB, peak {:.1} MiB",
        st.entries,
        mib(st.approx_bytes),
        mib(private_bytes()),
        mib(private_bytes_and_peak().1)
    );

    if st.entries == 0 {
        println!("nothing indexed: run this example from an elevated shell");
        return;
    }

    let mut out = Vec::new();
    for q in ["notepad", "dll", "readme md", "zzzzqq", "a"] {
        let query = Query::new(q);
        // Warm-up run, then the timed one.
        out.clear();
        src.search(&query, 20, &Cancel::never(), &mut out);
        out.clear();
        let t = Instant::now();
        src.search(&query, 20, &Cancel::never(), &mut out);
        let took = t.elapsed();
        out.sort_by_key(|h| std::cmp::Reverse(h.score));
        println!("\n\"{q}\": {took:.2?}, {} hits", out.len());
        for h in out.iter().take(3) {
            println!("  {:>5}  {}  ({})", h.score, h.title, h.subtitle);
        }
    }

    println!("\nwatching the USN journal for 15 s: create, rename or delete a file now");
    let base = src.changes_applied();
    for s in 1..=15 {
        std::thread::sleep(Duration::from_secs(1));
        println!(
            "  {s:>2}s  changes applied: {}",
            src.changes_applied() - base
        );
    }
    let t = Instant::now();
    src.stop();
    println!(
        "stop() took {:.2?}; private bytes {:.1} MiB",
        t.elapsed(),
        mib(private_bytes())
    );
}
