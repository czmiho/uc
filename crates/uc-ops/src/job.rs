//! Jobs live in their own threads and know nothing about windows. A progress
//! dialog only observes a job, so "Background" just closes the dialog.

use parking_lot::{Condvar, Mutex};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime},
};
use uc_core::{VfsError, VfsPath, VfsRef, VfsResult};

pub type JobId = u64;

#[derive(Debug, Clone, PartialEq)]
pub enum JobState {
    Queued,
    Running,
    /// Needs a decision; other jobs go on meanwhile.
    Waiting,
    Done,
    Failed(VfsError),
    Cancelled,
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Done | Self::Failed(_) | Self::Cancelled)
    }
}

/// Where a file is, for a look at it while the job waits.
#[derive(Clone)]
pub struct Place(pub VfsRef);

impl std::fmt::Debug for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.id())
    }
}
impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        self.0.id() == other.0.id()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileInfo {
    /// `None` inside an archive that is being written.
    pub place: Option<Place>,
    pub path: VfsPath,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Question {
    /// The target exists.
    Conflict {
        source: FileInfo,
        target: FileInfo,
        /// Empty when the file cannot get another name.
        suggested_name: String,
        /// Whether the source can be added at the end of the target.
        can_append: bool,
        /// Somebody has changed the target since the source was made from it.
        changed: bool,
    },
    Error {
        error: VfsError,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Overwrite,
    OverwriteAll,
    /// Replace only targets older than the source.
    OverwriteOlderAll,
    /// Replace only targets that are smaller than the source.
    OverwriteSmallerAll,
    OverwriteLargerAll,
    /// Add the source at the end of the target.
    Append,
    Skip,
    SkipAll,
    Rename(String),
    AutoRenameAll,
    Retry,
    Cancel,
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub current: String,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Bytes per second, smoothed.
    pub speed: f64,
    pub elapsed: Duration,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let (a, b) = if self.bytes_total > 0 {
            (self.bytes_done, self.bytes_total)
        } else {
            (self.files_done, self.files_total)
        };
        if b == 0 { 0.0 } else { (a as f64 / b as f64).min(1.0) as f32 }
    }
    pub fn eta(&self) -> Option<Duration> {
        let left = self.bytes_total.checked_sub(self.bytes_done)?;
        (self.speed > 1.0 && self.bytes_total > 0)
            .then(|| Duration::from_secs_f64((left as f64 / self.speed).min(1e8)))
    }
}

struct Shared {
    state: JobState,
    paused: bool,
    /// Bytes per second; 0 is unlimited.
    limit: u64,
    /// Numbered, so that a late answer cannot decide about the next one.
    question: Option<(u64, Question)>,
    asked: u64,
    answer: Option<Answer>,
    current: String,
    log: Vec<String>,
    skipped: usize,
    started: Option<Instant>,
    finished: Option<Instant>,
}

struct Meter {
    at: Instant,
    bytes: u64,
    speed: f64,
}

pub struct Job {
    pub id: JobId,
    pub title: String,
    /// Jobs with the same queue name run one after another.
    pub queue: String,
    shared: Mutex<Shared>,
    wake: Condvar,
    cancelled: AtomicBool,
    files_done: AtomicU64,
    files_total: AtomicU64,
    bytes_done: AtomicU64,
    bytes_total: AtomicU64,
    /// Progress steps back when a transfer restarts; speed must not.
    moved: AtomicU64,
    meter: Mutex<Meter>,
}

impl Job {
    fn new(id: JobId, title: String, queue: String) -> Self {
        Self {
            id,
            title,
            queue,
            shared: Mutex::new(Shared {
                state: JobState::Queued,
                paused: false,
                limit: 0,
                question: None,
                asked: 0,
                answer: None,
                current: String::new(),
                log: Vec::new(),
                skipped: 0,
                started: None,
                finished: None,
            }),
            wake: Condvar::new(),
            cancelled: AtomicBool::new(false),
            files_done: AtomicU64::new(0),
            files_total: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
            moved: AtomicU64::new(0),
            meter: Mutex::new(Meter { at: Instant::now(), bytes: 0, speed: 0.0 }),
        }
    }

    pub fn state(&self) -> JobState {
        self.shared.lock().state.clone()
    }
    pub fn is_paused(&self) -> bool {
        self.shared.lock().paused
    }
    pub fn set_paused(&self, on: bool) {
        self.shared.lock().paused = on;
        self.wake.notify_all();
    }
    pub fn speed_limit(&self) -> u64 {
        self.shared.lock().limit
    }
    pub fn set_speed_limit(&self, bytes_per_second: u64) {
        self.shared.lock().limit = bytes_per_second;
        self.wake.notify_all();
    }
    pub fn cancel(&self) {
        // Under the lock, so a job about to wait cannot miss the wake-up.
        let _g = self.shared.lock();
        self.cancelled.store(true, Relaxed);
        self.wake.notify_all();
    }
    pub fn question(&self) -> Option<(u64, Question)> {
        self.shared.lock().question.clone()
    }
    pub fn answer(&self, question: u64, a: Answer) {
        let mut s = self.shared.lock();
        if s.question.as_ref().is_some_and(|q| q.0 == question) {
            s.answer = Some(a);
            self.wake.notify_all();
        }
    }
    /// Warnings and skipped files.
    pub fn log(&self) -> Vec<String> {
        self.shared.lock().log.clone()
    }
    /// How many lines the log has.
    pub fn warned(&self) -> usize {
        self.shared.lock().log.len()
    }
    /// How many files or directories were left out.
    pub fn skipped(&self) -> usize {
        self.shared.lock().skipped
    }

    pub fn progress(&self) -> Progress {
        let s = self.shared.lock();
        let end = s.finished.unwrap_or_else(Instant::now);
        let speed = {
            let mut m = self.meter.lock();
            let (dt, moved) = (m.at.elapsed().as_secs_f64(), self.moved.load(Relaxed));
            if dt > 0.4 {
                let now = (moved - m.bytes) as f64 / dt;
                m.speed = if m.speed == 0.0 { now } else { m.speed * 0.7 + now * 0.3 };
                m.at = Instant::now();
                m.bytes = moved;
            }
            m.speed
        };
        Progress {
            current: s.current.clone(),
            files_done: self.files_done.load(Relaxed),
            files_total: self.files_total.load(Relaxed),
            bytes_done: self.bytes_done.load(Relaxed),
            bytes_total: self.bytes_total.load(Relaxed),
            speed,
            elapsed: s.started.map_or(Duration::ZERO, |t| end - t),
        }
    }

    /// Blocks until the job ends (tests, command line).
    pub fn wait(&self) -> JobState {
        let mut s = self.shared.lock();
        while !s.state.is_finished() {
            self.wake.wait(&mut s);
        }
        s.state.clone()
    }

    /// Does it occupy its queue?
    fn holds_slot(&self) -> bool {
        let s = self.shared.lock();
        s.state == JobState::Running && !s.paused
    }
}

/// The running job's view of itself.
pub struct JobCtx {
    pub job: Arc<Job>,
    /// Scripted answers instead of a person.
    auto: Option<Box<dyn Fn(&Question) -> Answer + Send + Sync>>,
    throttle: Mutex<(Instant, u64)>,
    /// The job is given up behind so many bytes.
    enough: AtomicU64,
    exceeded: AtomicBool,
}

impl JobCtx {
    /// Run without a manager; questions go to `answer`.
    pub fn detached(answer: impl Fn(&Question) -> Answer + Send + Sync + 'static) -> Self {
        Self {
            job: Arc::new(Job::new(0, String::new(), String::new())),
            auto: Some(Box::new(answer)),
            throttle: Mutex::new((Instant::now(), 0)),
            enough: AtomicU64::new(u64::MAX),
            exceeded: AtomicBool::new(false),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.job.cancelled.load(Relaxed)
    }

    /// Call often: waits while paused and fails once cancelled.
    pub fn check(&self) -> VfsResult<()> {
        let mut s = self.job.shared.lock();
        while s.paused && !self.is_cancelled() {
            self.job.wake.wait(&mut s);
        }
        if self.is_cancelled() { Err(VfsError::cancelled()) } else { Ok(()) }
    }

    /// For files whose size only their end tells.
    pub fn give_up_after(&self, bytes: u64) {
        self.enough.store(bytes, Relaxed);
    }

    /// More than that has come, even if it was taken back.
    pub fn has_enough(&self) -> bool {
        self.exceeded.load(Relaxed)
    }

    /// Account for transferred bytes and keep to the speed limit.
    pub fn advance(&self, bytes: u64) -> VfsResult<()> {
        let before = self.job.bytes_done.fetch_add(bytes, Relaxed);
        if before.saturating_add(bytes) > self.enough.load(Relaxed) {
            self.exceeded.store(true, Relaxed);
            return Err(VfsError::cancelled());
        }
        self.job.moved.fetch_add(bytes, Relaxed);
        self.pace(bytes)
    }

    /// Only keep to the speed limit, when bytes that were counted already go
    /// on to a server.
    pub fn pace(&self, bytes: u64) -> VfsResult<()> {
        self.check()?;
        let mut t = self.throttle.lock();
        let mut s = self.job.shared.lock();
        if s.limit == 0 {
            *t = (Instant::now(), 0);
            return Ok(());
        }
        t.1 += bytes;
        while s.limit > 0 && !self.is_cancelled() {
            let due = t.0 + Duration::from_secs_f64(t.1 as f64 / s.limit as f64);
            if due <= Instant::now() || self.job.wake.wait_until(&mut s, due).timed_out() {
                break;
            }
        }
        // Forget the past, so a slow period does not earn a burst later.
        if t.0.elapsed() > Duration::from_secs(1) {
            *t = (Instant::now(), 0);
        }
        drop((s, t));
        if self.is_cancelled() { Err(VfsError::cancelled()) } else { Ok(()) }
    }

    /// A transfer starts over or failed: take its bytes back.
    pub fn retract(&self, bytes: u64) {
        let _ = self.job.bytes_done.try_update(Relaxed, Relaxed, |b| Some(b.saturating_sub(bytes)));
    }

    /// Count bytes that needed no transfer (skipped, renamed, resumed).
    pub fn credit(&self, bytes: u64) {
        self.job.bytes_done.fetch_add(bytes, Relaxed);
    }

    pub fn add_total(&self, files: u64, bytes: u64) {
        self.job.files_total.fetch_add(files, Relaxed);
        self.job.bytes_total.fetch_add(bytes, Relaxed);
    }
    pub fn file_done(&self) {
        self.job.files_done.fetch_add(1, Relaxed);
    }
    pub fn set_current(&self, s: impl Into<String>) {
        self.job.shared.lock().current = s.into();
    }
    pub fn warn(&self, s: impl Into<String>) {
        let mut g = self.job.shared.lock();
        if g.log.len() < 10_000 {
            g.log.push(s.into());
        }
    }
    /// Something was left out, and why.
    pub fn skip(&self, why: impl Into<String>) {
        self.warn(why);
        self.job.shared.lock().skipped += 1;
    }

    pub fn ask(&self, q: Question) -> Answer {
        if let Some(a) = &self.auto {
            return a(&q);
        }
        let mut s = self.job.shared.lock();
        s.asked += 1;
        s.question = Some((s.asked, q));
        s.answer = None;
        s.state = JobState::Waiting;
        self.job.wake.notify_all();
        let a = loop {
            if self.is_cancelled() {
                break Answer::Cancel;
            }
            if let Some(a) = s.answer.take() {
                break a;
            }
            self.job.wake.wait(&mut s);
        };
        s.question = None;
        s.state = JobState::Running;
        a
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    Now,
    /// Wait for earlier jobs of the same queue.
    Queue,
}

type Work = Box<dyn FnOnce(&JobCtx) -> VfsResult<()> + Send>;

#[derive(Default)]
struct Inner {
    jobs: Vec<Arc<Job>>,
    pending: Vec<(JobId, Work)>,
    next: JobId,
}

/// Background Transfer Manager.
#[derive(Clone, Default)]
pub struct JobManager(Arc<Mutex<Inner>>);

impl JobManager {
    pub fn submit(
        &self,
        title: impl Into<String>,
        queue: impl Into<String>,
        start: Start,
        work: impl FnOnce(&JobCtx) -> VfsResult<()> + Send + 'static,
    ) -> Arc<Job> {
        let mut m = self.0.lock();
        m.next += 1;
        let job = Arc::new(Job::new(m.next, title.into(), queue.into()));
        m.jobs.push(job.clone());
        drop(m);
        match start {
            Start::Now => self.run(job.clone(), Box::new(work)),
            Start::Queue => {
                self.0.lock().pending.push((job.id, Box::new(work)));
                self.schedule();
            }
        }
        job
    }

    fn run(&self, job: Arc<Job>, work: Work) {
        {
            let mut s = job.shared.lock();
            s.state = JobState::Running;
            s.started = Some(Instant::now());
        }
        *job.meter.lock() = Meter { at: Instant::now(), bytes: 0, speed: 0.0 };
        let mgr = self.clone();
        std::thread::Builder::new()
            .name(format!("job-{}", job.id))
            .spawn(move || {
                let ctx = JobCtx {
                    job: job.clone(),
                    auto: None,
                    throttle: Mutex::new((Instant::now(), 0)),
                    enough: AtomicU64::new(u64::MAX),
                    exceeded: AtomicBool::new(false),
                };
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    ctx.check()?;
                    work(&ctx)
                }));
                let state = match r {
                    Ok(Ok(())) => JobState::Done,
                    Ok(Err(e)) if e.is_cancelled() => JobState::Cancelled,
                    Ok(Err(e)) => JobState::Failed(e),
                    Err(_) => JobState::Failed(VfsError::io("internal error")),
                };
                {
                    let mut s = job.shared.lock();
                    s.state = state;
                    s.question = None;
                    s.finished = Some(Instant::now());
                }
                job.wake.notify_all();
                mgr.schedule();
            })
            .expect("spawn job thread");
    }

    /// Start queued jobs whose queue is free. Also call it after pausing or
    /// when a job begins to wait; [`JobManager::jobs`] does so.
    pub fn schedule(&self) {
        let mut start: Vec<(Arc<Job>, Work)> = Vec::new();
        {
            let mut m = self.0.lock();
            let mut busy: HashSet<String> =
                m.jobs.iter().filter(|j| j.holds_slot()).map(|j| j.queue.clone()).collect();
            // `jobs` holds the user's order.
            let order: Vec<Arc<Job>> = m.jobs.clone();
            for j in order {
                let Some(i) = m.pending.iter().position(|(id, _)| *id == j.id) else { continue };
                if j.cancelled.load(Relaxed) {
                    drop(m.pending.remove(i));
                    let mut s = j.shared.lock();
                    s.state = JobState::Cancelled;
                    s.finished = Some(Instant::now());
                    drop(s);
                    j.wake.notify_all();
                } else if !j.is_paused() && busy.insert(j.queue.clone()) {
                    start.push((j, m.pending.remove(i).1));
                }
            }
            // Mark as running before the lock is released, otherwise a second
            // caller could fill the same slot.
            for (j, _) in &start {
                j.shared.lock().state = JobState::Running;
            }
        }
        for (j, w) in start {
            self.run(j, w);
        }
    }

    pub fn jobs(&self) -> Vec<Arc<Job>> {
        self.schedule();
        self.0.lock().jobs.clone()
    }

    /// Reorder a waiting job.
    pub fn move_job(&self, id: JobId, up: bool) {
        let m = &mut *self.0.lock();
        let Some(i) = m.jobs.iter().position(|j| j.id == id) else { return };
        let j = if up { i.checked_sub(1) } else { Some(i + 1).filter(|k| *k < m.jobs.len()) };
        if let Some(j) = j {
            m.jobs.swap(i, j);
        }
    }

    /// Take a job out of its queue and run it in parallel.
    pub fn start_now(&self, id: JobId) {
        let found = {
            let mut m = self.0.lock();
            match (
                m.pending.iter().position(|(j, _)| *j == id),
                m.jobs.iter().find(|j| j.id == id).cloned(),
            ) {
                (Some(i), Some(j)) => Some((j, m.pending.remove(i).1)),
                _ => None,
            }
        };
        if let Some((j, w)) = found {
            self.run(j, w);
        }
    }

    pub fn clear_finished(&self) {
        self.0.lock().jobs.retain(|j| !j.state().is_finished());
    }

    pub fn active(&self) -> usize {
        self.0.lock().jobs.iter().filter(|j| !j.state().is_finished()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn until(f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn queue_is_sequential_and_ordered() {
        let m = JobManager::default();
        let (go, gate) = mpsc::channel::<()>();
        let done = Arc::new(Mutex::new(Vec::new()));
        let first = m.submit("a", "q", Start::Queue, move |_| {
            gate.recv().unwrap();
            Ok(())
        });
        let mk = |n: &'static str| {
            let d = done.clone();
            m.submit(n, "q", Start::Queue, move |_| {
                d.lock().push(n);
                Ok(())
            })
        };
        let (b, c) = (mk("b"), mk("c"));
        let other = m.submit("x", "other", Start::Queue, |_| Ok(()));
        assert_eq!(other.wait(), JobState::Done);
        assert_eq!(b.state(), JobState::Queued);
        m.move_job(c.id, true);
        go.send(()).unwrap();
        for j in [first, b, c] {
            assert_eq!(j.wait(), JobState::Done);
        }
        assert_eq!(*done.lock(), ["c", "b"]);
        m.clear_finished();
        assert!(m.jobs().is_empty());
    }

    #[test]
    fn waiting_job_frees_the_queue() {
        let m = JobManager::default();
        let asking = m.submit("a", "q", Start::Queue, |c| {
            match c.ask(Question::Error { error: VfsError::io("x") }) {
                Answer::Skip => Ok(()),
                _ => Err(VfsError::io("wrong")),
            }
        });
        let next = m.submit("b", "q", Start::Queue, |_| Ok(()));
        until(|| {
            m.jobs();
            next.state() == JobState::Done
        });
        assert_eq!(asking.state(), JobState::Waiting);
        let n = asking.question().unwrap().0;
        // An answer to another question changes nothing.
        asking.answer(n + 1, Answer::Cancel);
        asking.answer(n, Answer::Skip);
        assert_eq!(asking.wait(), JobState::Done);
    }

    #[test]
    fn pause_cancel_and_panic() {
        let m = JobManager::default();
        let endless = |c: &JobCtx| {
            loop {
                c.advance(1)?;
                std::thread::sleep(Duration::from_micros(100));
            }
        };
        let j = m.submit("a", "q", Start::Now, endless);
        let other = m.submit("b", "q", Start::Now, endless);
        let bytes = |j: &Job| j.progress().bytes_done;
        until(|| bytes(&j) > 3);
        j.set_paused(true);
        let (n, seen) = (bytes(&j), bytes(&other));
        // A sign that the computer had time for them.
        until(|| bytes(&other) > seen + 300);
        // One byte may have been counted right before it looked.
        assert!(bytes(&j) <= n + 1);
        j.set_paused(false);
        until(|| bytes(&j) > n + 1);
        for j in [j, other] {
            j.cancel();
            assert_eq!(j.wait(), JobState::Cancelled);
        }
        // The attempt that was too much is taken back, but not forgotten.
        let c = JobCtx::detached(|_| Answer::Skip);
        c.give_up_after(5);
        assert!(c.advance(5).is_ok() && !c.has_enough());
        assert!(c.advance(1).is_err());
        c.retract(6);
        assert!(c.has_enough());
        let asking = m.submit("a", "q", Start::Now, |c| {
            c.ask(Question::Error { error: VfsError::io("x") });
            c.check()
        });
        until(|| asking.state() == JobState::Waiting);
        asking.cancel();
        assert_eq!(asking.wait(), JobState::Cancelled);
        let p = m.submit("p", "q", Start::Now, |_| panic!("expected by the test"));
        assert!(matches!(p.wait(), JobState::Failed(_)));
    }

    #[test]
    fn speed_limit() {
        let t = Instant::now();
        let c = JobCtx::detached(|_| Answer::Cancel);
        c.job.set_speed_limit(1_000_000);
        for _ in 0..30 {
            c.advance(10_000).unwrap();
        }
        let e = t.elapsed().as_secs_f64();
        // How long it takes at most depends on what else the computer does.
        assert!(e >= 0.3, "{e}");
    }
}
