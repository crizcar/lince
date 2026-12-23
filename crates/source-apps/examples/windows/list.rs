//! Lists every installed app: `cargo run -p lince-source-apps --example list`.
//!
//! `--mem` prints what the catalog costs instead (no app names): private
//! bytes before, at the peak of and after loading, the DLLs and threads that
//! stay behind, and the heap allocations of a search.
//!
//! ```sh
//! list --mem                       # enumerate the shell (first run of lince)
//! list --mem --save apps.cache     # ... and write the catalog cache
//! list --mem --cache apps.cache    # start from the cache, then refresh
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use lince_core::{Cancel, Query, Source};
use lince_source_apps::AppSource;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
    TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};

/// Counts this program's own (Rust) heap; the shell's allocations only show
/// up in the process counters.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call unchanged to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Relaxed);
        ALLOCS.fetch_add(1, Relaxed);
        // SAFETY: same contract as ours.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: `ptr` came from `System` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| {
        let at = args.iter().position(|a| a == flag)?;
        args.get(at + 1).cloned()
    };
    if args.iter().any(|a| a == "--mem") {
        measure(value("--cache"), value("--save"));
        return;
    }
    let t = Instant::now();
    let apps = AppSource::load();
    let took = t.elapsed();
    apps.for_each_app(|name, id, subtitle| println!("{name} | {id} | {subtitle}"));
    println!("---");
    println!(
        "{} apps loaded in {:.1} ms",
        apps.len(),
        took.as_secs_f64() * 1000.0
    );
}

fn measure(cache: Option<String>, save: Option<String>) {
    let text = cache.map(|p| std::fs::read_to_string(p).expect("read the cache"));
    report("start");
    let before = (modules(), LIVE.load(Relaxed));

    let t = Instant::now();
    let apps = match &text {
        Some(text) => AppSource::from_cache(text).expect("a usable cache"),
        None => AppSource::load(),
    };
    println!(
        "{}: {} apps in {:.1} ms",
        if text.is_some() { "from cache" } else { "load" },
        apps.len(),
        ms(t)
    );
    println!("catalog heap: {} bytes", LIVE.load(Relaxed) - before.1);
    report("loaded");

    if text.is_some() {
        let allocs = ALLOCS.load(Relaxed);
        let t = Instant::now();
        let changed = apps.refresh();
        println!(
            "refresh: {:.1} ms, changed: {changed}, {} allocations",
            ms(t),
            ALLOCS.load(Relaxed) - allocs
        );
        report("refreshed");
    }
    // Let the shell's worker threads wind down.
    std::thread::sleep(Duration::from_secs(2));
    report("idle 2 s");
    let new: Vec<String> = modules().difference(&before.0).cloned().collect();
    println!("DLLs still loaded ({}): {}", new.len(), new.join(" "));

    for q in ["a", "no", "note", "vsc", "zzzz"] {
        let query = Query::new(q);
        let mut out = Vec::with_capacity(64);
        let allocs = ALLOCS.load(Relaxed);
        let t = Instant::now();
        for _ in 0..200 {
            out.clear();
            apps.search(&query, 8, &Cancel::never(), &mut out);
        }
        println!(
            "search {q:?}: {} hits, {} allocations, {:.1} µs",
            out.len(),
            (ALLOCS.load(Relaxed) - allocs) / 200,
            ms(t) * 1000.0 / 200.0
        );
    }
    if let (Some(path), Some(text)) = (save, apps.cache_text()) {
        println!("cache: {} bytes", text.len());
        std::fs::write(path, text).expect("write the cache");
    }
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

fn report(stage: &str) {
    let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: `c` is as large as `size` says; the EX layout extends the plain
    // one, which is how the API is meant to be called.
    unsafe {
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        );
    }
    let mb = |b: usize| b as f64 / (1024.0 * 1024.0);
    println!(
        "  {stage:<10} private {:>6.2} MB  peak {:>6.2} MB  working set {:>6.2} MB  DLLs {:>3}  threads {}",
        mb(c.PrivateUsage),
        mb(c.PeakPagefileUsage),
        mb(c.WorkingSetSize),
        modules().len(),
        threads()
    );
}

/// Names of the DLLs loaded in this process, lowercased.
fn modules() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    // SAFETY: a snapshot of our own modules, walked with a correctly sized
    // entry and closed once (by `Owned`).
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, 0) else {
            return out;
        };
        let snap = windows::core::Owned::new(snap);
        let mut e = MODULEENTRY32W {
            dwSize: size_of::<MODULEENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Module32FirstW(*snap, &mut e).is_ok();
        while more {
            let len = e.szModule.iter().position(|&c| c == 0).unwrap_or(0);
            out.insert(String::from_utf16_lossy(&e.szModule[..len]).to_lowercase());
            more = Module32NextW(*snap, &mut e).is_ok();
        }
    }
    out
}

/// Threads of this process.
fn threads() -> usize {
    let mut n = 0;
    // SAFETY: as in `modules`; thread snapshots are system-wide, so filter.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
            return n;
        };
        let snap = windows::core::Owned::new(snap);
        let pid = GetCurrentProcessId();
        let mut e = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = Thread32First(*snap, &mut e).is_ok();
        while more {
            n += usize::from(e.th32OwnerProcessID == pid);
            more = Thread32Next(*snap, &mut e).is_ok();
        }
    }
    n
}
