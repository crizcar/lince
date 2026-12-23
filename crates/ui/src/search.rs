//! The long-lived search worker: "latest query wins". No Win32 here; results
//! are handed to a delivery callback (the window posts a message from it).

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lince_core::{Cancel, CancelSource, Hit, Query};
use parking_lot::{Condvar, Mutex};

/// After taking a job, wait this long for a newer one, so keystrokes that
/// were queued together cost one search. Windows rounds the wait up to the
/// next timer tick (at most ~16 ms).
const SETTLE: Duration = Duration::from_millis(5);
/// Minimum time between two searches: a fast burst (key repeat) is searched at
/// most this often, while a key pressed after a pause is not delayed by it.
const MIN_INTERVAL: Duration = Duration::from_millis(40);

/// When the job taken at `now` should be searched.
fn start_at(now: Instant, last_start: Option<Instant>) -> Instant {
    let settled = now + SETTLE;
    last_start.map_or(settled, |last| settled.max(last + MIN_INTERVAL))
}

struct Job {
    generation: u64,
    text: String,
    token: Cancel,
}

#[derive(Default)]
struct Slot {
    job: Option<Job>,
    quit: bool,
}

struct Shared {
    slot: Mutex<Slot>,
    cv: Condvar,
    cancel: CancelSource,
}

/// One worker thread fed by a single-slot "channel": submitting a query
/// replaces any query not yet started and cancels the one running.
pub struct SearchWorker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl SearchWorker {
    /// Start the worker. `search` runs on the worker thread; `deliver` is
    /// called there too with `(generation, hits)` for searches that were not
    /// cancelled.
    pub fn spawn<S, D>(search: S, deliver: D) -> std::io::Result<Self>
    where
        S: Fn(&Query, &Cancel) -> Vec<Hit> + Send + 'static,
        D: Fn(u64, Vec<Hit>) + Send + 'static,
    {
        let shared = Arc::new(Shared {
            slot: Mutex::new(Slot::default()),
            cv: Condvar::new(),
            cancel: CancelSource::new(),
        });
        let worker_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("lince-search".into())
            .spawn(move || run(&worker_shared, search, deliver))?;
        Ok(SearchWorker {
            shared,
            thread: Some(thread),
        })
    }

    /// Queue a search, cancelling whatever is pending or running.
    pub fn submit(&self, generation: u64, text: &str) {
        let token = self.shared.cancel.next();
        let mut slot = self.shared.slot.lock();
        slot.job = Some(Job {
            generation,
            text: text.to_string(),
            token,
        });
        drop(slot);
        self.shared.cv.notify_one();
    }

    /// Cancel pending and running searches without starting a new one.
    pub fn cancel(&self) {
        let _ = self.shared.cancel.next();
        self.shared.slot.lock().job = None;
    }
}

fn run<S, D>(shared: &Shared, search: S, deliver: D)
where
    S: Fn(&Query, &Cancel) -> Vec<Hit>,
    D: Fn(u64, Vec<Hit>),
{
    let mut last_start = None;
    loop {
        let job = {
            let mut slot = shared.slot.lock();
            let mut job = loop {
                if slot.quit {
                    return;
                }
                if let Some(job) = slot.job.take() {
                    break job;
                }
                shared.cv.wait(&mut slot);
            };
            // Coalesce bursts: the newest job replaces this one.
            let deadline = start_at(Instant::now(), last_start);
            loop {
                if slot.quit {
                    return;
                }
                if let Some(newer) = slot.job.take() {
                    job = newer;
                }
                // Cancelled (newer job superseded it, or `cancel`): nothing to wait for.
                if job.token.is_cancelled() {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                shared.cv.wait_for(&mut slot, deadline - now);
            }
            job
        };
        if job.token.is_cancelled() {
            continue;
        }
        last_start = Some(Instant::now());
        let query = Query::new(&job.text);
        let hits = search(&query, &job.token);
        if !job.token.is_cancelled() {
            deliver(job.generation, hits);
        }
    }
}

impl Drop for SearchWorker {
    fn drop(&mut self) {
        let _ = self.shared.cancel.next();
        {
            let mut slot = self.shared.slot.lock();
            slot.quit = true;
            slot.job = None;
        }
        self.shared.cv.notify_one();
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            eprintln!("lince-ui: search worker panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lince_core::{Action, Kind};
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    fn hit(title: &str) -> Hit {
        Hit {
            kind: Kind::File,
            title: title.to_string(),
            subtitle: String::new(),
            score: 1,
            matched: Vec::new(),
            action: Action::OpenPath(PathBuf::from(title)),
        }
    }

    #[test]
    fn delivers_results_with_generation() {
        let (tx, rx) = mpsc::channel();
        let w = SearchWorker::spawn(
            |q, _c| vec![hit(&q.raw)],
            move |g, hits| {
                let _ = tx.send((g, hits));
            },
        )
        .unwrap();
        w.submit(7, " note ");
        let (g, hits) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(g, 7);
        assert_eq!(hits[0].title, "note");
    }

    #[test]
    fn latest_query_wins_and_cancels_running() {
        let (tx, rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let w = SearchWorker::spawn(
            move |q, c| {
                if q.raw == "slow" {
                    let _ = started_tx.send(());
                    // Spin until cancelled (a real source checks regularly).
                    for _ in 0..500 {
                        if c.is_cancelled() {
                            return Vec::new();
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                vec![hit(&q.raw)]
            },
            move |g, hits| {
                let _ = tx.send((g, hits));
            },
        )
        .unwrap();
        w.submit(1, "slow");
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        w.submit(2, "a");
        w.submit(3, "ab");
        let (g, hits) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // The slow search was cancelled and "a" was superseded before it started.
        assert_eq!(g, 3);
        assert_eq!(hits[0].title, "ab");
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn burst_of_submits_runs_one_search() {
        let (tx, rx) = mpsc::channel();
        let (seen_tx, seen_rx) = mpsc::channel();
        let w = SearchWorker::spawn(
            move |q, _c| {
                let _ = seen_tx.send(q.raw.clone());
                vec![hit(&q.raw)]
            },
            move |g, hits| {
                let _ = tx.send((g, hits));
            },
        )
        .unwrap();
        // Well inside the coalescing window.
        w.submit(1, "r");
        w.submit(2, "ru");
        w.submit(3, "rus");
        let (g, hits) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(g, 3);
        assert_eq!(hits[0].title, "rus");
        assert_eq!(seen_rx.try_recv().unwrap(), "rus");
        assert!(
            seen_rx.try_recv().is_err(),
            "only the last query is searched"
        );
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn only_bursts_wait_for_the_interval() {
        let now = Instant::now() + Duration::from_secs(1);
        assert_eq!(start_at(now, None), now + SETTLE);
        // After a pause the previous search does not matter.
        assert_eq!(start_at(now, Some(now - MIN_INTERVAL)), now + SETTLE);
        // Right after a search: wait for the rest of the interval.
        let last = now - Duration::from_millis(10);
        assert_eq!(start_at(now, Some(last)), last + MIN_INTERVAL);
    }

    /// Submit-to-deliver time of isolated keystrokes with a free search.
    #[test]
    #[ignore = "timing measurement; run with --nocapture"]
    fn isolated_key_latency() {
        let (tx, rx) = mpsc::channel::<u64>();
        let w = SearchWorker::spawn(
            |_q, _c| Vec::new(),
            move |g, _| {
                let _ = tx.send(g);
            },
        )
        .unwrap();
        let mut ms: Vec<f64> = (0..60)
            .map(|i| {
                // A typing pause, not a multiple of the timer tick.
                std::thread::sleep(Duration::from_millis(101 + i % 13));
                let t = Instant::now();
                w.submit(i, "a");
                rx.recv_timeout(Duration::from_secs(5)).unwrap();
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        println!(
            "isolated key: median {:.1} ms, p90 {:.1} ms, max {:.1} ms",
            ms[ms.len() / 2],
            ms[ms.len() * 9 / 10],
            ms[ms.len() - 1]
        );
    }

    #[test]
    fn cancel_drops_pending() {
        let (tx, rx) = mpsc::channel::<u64>();
        let w = SearchWorker::spawn(
            |_q, _c| Vec::new(),
            move |g, _| {
                let _ = tx.send(g);
            },
        )
        .unwrap();
        w.submit(1, "x");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        w.cancel();
        drop(w); // joins the thread without hanging
    }
}
