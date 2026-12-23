use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{FileIndexOptions, FileSource, IndexEvent};
use lince_core::{Cancel, Query, Source};

struct Fixture {
    base: PathBuf,
    src: Arc<FileSource>,
}

impl Fixture {
    fn new(tag: &str, fill: impl FnOnce(&Path)) -> Fixture {
        let base = std::env::temp_dir().join(format!("lince-watch-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("root")).unwrap();
        fill(&base.join("root"));
        let (tx, rx) = mpsc::channel();
        let src = FileSource::start(
            FileIndexOptions {
                roots: vec![base.join("root")],
                ..Default::default()
            },
            move |e| {
                let _ = tx.send(e);
            },
        );
        while !matches!(
            rx.recv_timeout(Duration::from_secs(60)).unwrap(),
            IndexEvent::Ready { .. }
        ) {}
        Fixture { base, src }
    }

    fn root(&self) -> PathBuf {
        self.base.join("root")
    }

    /// Paths found for `name`, relative to the root.
    fn find(&self, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        self.src
            .search(&Query::new(name), 50, &Cancel::never(), &mut out);
        let mut out: Vec<String> = out
            .iter()
            .map(|h| {
                let p = h.action.path().unwrap();
                let p = p.strip_prefix(self.root().canonicalize().unwrap()).unwrap();
                p.to_str().unwrap().to_string()
            })
            .collect();
        out.sort();
        out
    }

    fn wait(&self, name: &str, want: &[&str]) {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            let got = self.find(name);
            if got == want {
                return;
            }
            assert!(Instant::now() < until, "{name}: {got:?}, not {want:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.src.stop();
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn follows_files_and_folders() {
    let f = Fixture::new("follow", |r| {
        fs::create_dir_all(r.join("a/b")).unwrap();
        fs::create_dir_all(r.join("c")).unwrap();
    });
    let r = f.root();
    // Right after the scan, maybe before the watches are in place.
    fs::write(r.join("a/b/zebra1"), "").unwrap();
    f.wait("zebra", &["a/b/zebra1"]);
    // A new folder with contents, and then something new in it.
    fs::create_dir_all(r.join("c/new/deep")).unwrap();
    fs::write(r.join("c/new/deep/walrus1"), "").unwrap();
    f.wait("walrus", &["c/new/deep/walrus1"]);
    fs::write(r.join("c/new/deep/walrus2"), "").unwrap();
    f.wait("walrus", &["c/new/deep/walrus1", "c/new/deep/walrus2"]);
    // A folder moves; its watches go with it.
    fs::rename(r.join("c/new"), r.join("a/moved")).unwrap();
    f.wait("walrus", &["a/moved/deep/walrus1", "a/moved/deep/walrus2"]);
    fs::remove_file(r.join("a/moved/deep/walrus1")).unwrap();
    f.wait("walrus", &["a/moved/deep/walrus2"]);
    // Out of the root, changed there, and back.
    fs::rename(r.join("a/moved"), f.base.join("out")).unwrap();
    f.wait("walrus", &[]);
    fs::write(f.base.join("out/deep/walrus3"), "").unwrap();
    fs::rename(f.base.join("out"), r.join("back")).unwrap();
    f.wait("walrus", &["back/deep/walrus2", "back/deep/walrus3"]);
    fs::write(r.join("back/deep/walrus4"), "").unwrap();
    fs::remove_file(r.join("back/deep/walrus2")).unwrap();
    f.wait("walrus", &["back/deep/walrus3", "back/deep/walrus4"]);
    // Deleted and made again with the same name.
    fs::remove_dir_all(r.join("back")).unwrap();
    fs::create_dir_all(r.join("back")).unwrap();
    fs::write(r.join("back/walrus5"), "").unwrap();
    f.wait("walrus", &["back/walrus5"]);
    // The new one is followed too.
    fs::write(r.join("back/walrus6"), "").unwrap();
    f.wait("walrus", &["back/walrus5", "back/walrus6"]);
    // The same with a folder inside, which keeps its name as well.
    fs::create_dir_all(r.join("back/in")).unwrap();
    fs::write(r.join("back/in/walrus7"), "").unwrap();
    f.wait(
        "walrus",
        &["back/in/walrus7", "back/walrus5", "back/walrus6"],
    );
    fs::remove_dir_all(r.join("back")).unwrap();
    fs::create_dir_all(r.join("back/in")).unwrap();
    f.wait("walrus", &[]);
    fs::write(r.join("back/in/walrus8"), "").unwrap();
    f.wait("walrus", &["back/in/walrus8"]);
}

/// More events than the kernel queues (16384 by default) in one go.
#[test]
fn survives_a_queue_overflow() {
    let f = Fixture::new("flood", |r| {
        for d in 0..40 {
            fs::create_dir_all(r.join(format!("d{d}"))).unwrap();
        }
    });
    let r = f.root();
    fs::write(r.join("d0/warmup"), "").unwrap();
    f.wait("warmup", &["d0/warmup"]);
    for i in 0..30_000 {
        let file = r.join(format!("d{}/tmp{i}", i % 40));
        fs::write(&file, "").unwrap();
        fs::remove_file(&file).unwrap();
    }
    fs::write(r.join("d39/ostrich"), "").unwrap();
    f.wait("ostrich", &["d39/ostrich"]);
}

#[test]
fn stop_is_quick() {
    let f = Fixture::new("stop", |r| fs::create_dir_all(r.join("a")).unwrap());
    let t = Instant::now();
    f.src.stop();
    assert!(t.elapsed() < Duration::from_secs(2));
}

/// Time and memory with 50,000 folders and 200,000 files. Prints the
/// figures; run it with `--ignored --nocapture`, as root to read how much the
/// kernel uses.
#[test]
#[ignore]
fn measure_fifty_thousand_folders() {
    let memory = || {
        let t = fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
        t.lines()
            .filter(|l| l.starts_with("Private_"))
            .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            .sum::<u64>()
    };
    // Kernel memory that is in use for good: what can be dropped, is.
    let kernel = || {
        // Folders are let go one level at a time.
        for _ in 0..10 {
            let _ = fs::write("/proc/sys/vm/drop_caches", "2");
        }
        let t = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let slab = t.lines().find(|l| l.starts_with("Slab:"));
        slab.and_then(|l| l.split_whitespace().nth(1)?.parse::<i64>().ok())
            .unwrap_or(0)
    };
    let base = std::env::temp_dir().join(format!("lince-many-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    for i in 0..50_000 {
        let dir = base.join(format!("group{}/project{}/dir{i}", i % 50, i % 1000));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..4 {
            fs::write(dir.join(format!("file{f}.txt")), "").unwrap();
        }
    }
    println!("private KiB before: {}", memory());
    let (tx, rx) = mpsc::channel();
    let start = Instant::now();
    let src = FileSource::start(
        FileIndexOptions {
            roots: vec![base.clone()],
            ..Default::default()
        },
        move |e| {
            let _ = tx.send(e);
        },
    );
    while !matches!(rx.recv().unwrap(), IndexEvent::Ready { .. }) {}
    println!("scanned in {:?}, {:?}", start.elapsed(), src.stats());
    let find = |name: &str| {
        let mut out = Vec::new();
        src.search(&Query::new(name), 5, &Cancel::never(), &mut out);
        !out.is_empty()
    };
    let change = |name: &str| {
        let start = Instant::now();
        fs::write(base.join("group7/project7/dir7").join(name), "").unwrap();
        while !find(name) {
            assert!(start.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("{name}: seen after {:?}", start.elapsed());
    };
    change("firstchange");
    change("secondchange");
    println!(
        "watches: {}, private KiB: {}",
        super::IN_USE.load(super::Ordering::Relaxed),
        memory()
    );
    let watching = kernel();
    src.stop();
    println!("kernel KiB for the watches: {}", watching - kernel());
    fs::remove_dir_all(&base).unwrap();
}

/// With more folders than watches, the outer ones are followed at once and
/// the rest is compared now and then. Run it alone, with a small
/// `fs.inotify.max_user_watches`.
#[test]
#[ignore]
fn too_few_watches() {
    let limit = super::limit();
    assert!(limit < 10_000, "lower fs.inotify.max_user_watches first");
    super::RECHECK.store(8000, super::Ordering::Relaxed);
    let f = Fixture::new("few", |r| {
        for i in 0..limit * 2 {
            fs::create_dir_all(r.join(format!("top{}/mid/d{i}", i % 10))).unwrap();
        }
    });
    let r = f.root();
    std::thread::sleep(Duration::from_secs(1));
    let used = super::IN_USE.load(super::Ordering::Relaxed);
    assert!(used <= limit && used > limit / 2, "{used} of {limit}");
    let start = Instant::now();
    fs::write(r.join("top3/mid/outer"), "").unwrap();
    f.wait("outer", &["top3/mid/outer"]);
    println!("outer folder: {:?}", start.elapsed());
    // One in each group: a quarter of the folders or more have no watch.
    let inner: Vec<String> = (0..10).map(|i| format!("top{i}/mid/d{i}/inner")).collect();
    for file in &inner {
        fs::write(r.join(file), "").unwrap();
    }
    std::thread::sleep(Duration::from_millis(1500));
    let early = f.find("inner").len();
    assert!((1..10).contains(&early), "{early} of 10 had a watch");
    f.wait(
        "inner",
        &inner.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    println!("inner folder: {:?}", start.elapsed());
}
