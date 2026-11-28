//! Copy / move engine. Runs on a worker thread and talks to the UI through
//! an async channel. Supports pause, cancel, conflict decisions and progress.
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Copy,
    Move,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    Replace,
    /// Folders only: put the contents into the existing one.
    Merge,
    Skip,
    KeepBoth,
    Cancel,
}

pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub files_done: usize,
    pub files_total: usize,
    pub current: String,
    /// bytes per second
    pub speed: f64,
    /// Bytes/s over the whole job, for the remaining time; 0 until it means
    /// something.
    pub average: f64,
}

pub enum Msg {
    Scanning,
    Progress(Progress),
    Conflict {
        name: String,
        /// The existing item is a folder: Merge instead of Replace.
        folder: bool,
        reply: mpsc::Sender<(Decision, bool)>,
    },
    Finished {
        errors: Vec<String>,
        cancelled: bool,
        bytes: u64,
        files: usize,
        elapsed: Duration,
    },
}

/// Shared pause / cancel switches, controlled by the UI.
pub struct Control {
    paused: Mutex<bool>,
    cv: Condvar,
    cancel: AtomicBool,
}

impl Control {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            paused: Mutex::new(false),
            cv: Condvar::new(),
            cancel: AtomicBool::new(false),
        })
    }
    pub fn set_paused(&self, p: bool) {
        *self.paused.lock().unwrap() = p;
        self.cv.notify_all();
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.set_paused(false);
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
    /// Blocks while paused. Returns true if we actually waited.
    fn wait_if_paused(&self) -> bool {
        let mut g = self.paused.lock().unwrap();
        let mut waited = false;
        while *g && !self.cancelled() {
            waited = true;
            g = self.cv.wait(g).unwrap();
        }
        waited
    }
}

/// Sources waiting to be picked up by a running job. The UI adds to it (drag
/// and drop); the engine closes it when it has nothing left to do.
#[derive(Default)]
pub struct Queue {
    /// (batches not yet taken, closed)
    inner: Mutex<(Vec<Vec<PathBuf>>, bool)>,
}

impl Queue {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }
    /// Returns false if the job already ended: the caller must start a new one.
    pub fn add(&self, sources: Vec<PathBuf>) -> bool {
        let mut g = self.inner.lock().unwrap();
        if g.1 {
            return false;
        }
        g.0.push(sources);
        true
    }
    fn take(&self) -> Vec<Vec<PathBuf>> {
        std::mem::take(&mut self.inner.lock().unwrap().0)
    }
    /// Closes the queue, unless something arrived in the meantime.
    fn close_if_empty(&self) -> bool {
        let mut g = self.inner.lock().unwrap();
        if g.0.is_empty() {
            g.1 = true;
        }
        g.1
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    File,
    Dir,
    Link,
}

struct Entry {
    src: PathBuf,
    dst: PathBuf,
    kind: Kind,
    size: u64,
    /// Which drop (or command line) the entry comes from.
    batch: usize,
}

struct State {
    done: u64,
    total: u64,
    files_done: usize,
    files_total: usize,
    current: String,
    samples: VecDeque<(Instant, u64)>,
    speed: f64,
    last_report: Instant,
    /// Bytes really copied and the time it took: skipped or renamed items,
    /// pauses and open questions are left out of the average.
    copied: u64,
    busy: Duration,
    mark: Instant,
    tx: async_channel::Sender<Msg>,
}

/// The average is not shown before this much copying.
const AVERAGE_AFTER: Duration = Duration::from_secs(3);

impl State {
    /// Adds the time since the last mark to the time spent copying.
    fn tick(&mut self) {
        let now = Instant::now();
        self.busy += now.duration_since(self.mark);
        self.mark = now;
    }

    fn average(&self) -> f64 {
        if self.busy < AVERAGE_AFTER {
            return 0.0;
        }
        self.copied as f64 / self.busy.as_secs_f64()
    }

    fn report(&mut self, force: bool) {
        let now = Instant::now();
        if !force && now.duration_since(self.last_report) < Duration::from_millis(100) {
            return;
        }
        self.last_report = now;
        self.samples.push_back((now, self.done));
        while let Some(&(t, _)) = self.samples.front() {
            if now.duration_since(t) > Duration::from_secs(2) {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        // Too little elapsed time (e.g. right at the end of a file) gives a
        // meaningless value: keep the last good one instead of dropping to 0.
        if let Some(&(t, b)) = self.samples.front() {
            let dt = now.duration_since(t).as_secs_f64();
            if dt > 0.5 {
                self.speed = (self.done.saturating_sub(b)) as f64 / dt;
            }
        }
        let speed = self.speed;
        let average = self.average();
        let _ = self.tx.send_blocking(Msg::Progress(Progress {
            done: self.done,
            total: self.total,
            files_done: self.files_done,
            files_total: self.files_total,
            current: self.current.clone(),
            speed,
            average,
        }));
    }
}

fn scan(src: &Path, dst: &Path, out: &mut Vec<Entry>, total: &mut u64, errors: &mut Vec<String>) {
    let md = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) => {
            errors.push(format!("{}: {e}", src.display()));
            return;
        }
    };
    if md.file_type().is_symlink() {
        out.push(Entry {
            src: src.into(),
            dst: dst.into(),
            kind: Kind::Link,
            size: 0,
            batch: 0,
        });
    } else if md.is_dir() {
        out.push(Entry {
            src: src.into(),
            dst: dst.into(),
            kind: Kind::Dir,
            size: 0,
            batch: 0,
        });
        match fs::read_dir(src) {
            Ok(rd) => {
                for e in rd.flatten() {
                    scan(&e.path(), &dst.join(e.file_name()), out, total, errors);
                }
            }
            Err(e) => errors.push(format!("{}: {e}", src.display())),
        }
    } else {
        *total += md.len();
        out.push(Entry {
            src: src.into(),
            dst: dst.into(),
            kind: Kind::File,
            size: md.len(),
            batch: 0,
        });
    }
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// "name.ext" -> "name (copy).ext", "name (copy 2).ext", ...
fn unique_name(p: &Path, label: &str) -> PathBuf {
    let dir = p.parent().unwrap_or(Path::new("."));
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy()));
    let ext = ext.unwrap_or_default();
    let mut n = 1;
    loop {
        let name = if n == 1 {
            format!("{stem} ({label}){ext}")
        } else {
            format!("{stem} ({label} {n}){ext}")
        };
        let cand = dir.join(name);
        if !exists(&cand) {
            return cand;
        }
        n += 1;
    }
}

/// Turns the queued sources into work entries.
struct Intake {
    queue: Arc<Queue>,
    mode: Mode,
    dest: PathBuf,
    dest_c: PathBuf,
    msg_inside: String,
    msg_changed: String,
    work: VecDeque<Entry>,
    seen: HashSet<PathBuf>,
    batches: usize,
    renamed: usize,
    errors: Vec<String>,
}

impl Intake {
    fn pull(&mut self, ctl: &Control, st: &mut State) {
        let new = self.queue.take();
        if new.is_empty() {
            return;
        }
        for sources in new {
            self.batches += 1;
            for s in sources {
                if ctl.cancelled() {
                    return;
                }
                let Some(name) = s.file_name() else { continue };
                // The same item dropped twice is only processed once.
                if !self.seen.insert(std::path::absolute(&s).unwrap_or_else(|_| s.clone())) {
                    continue;
                }
                if let Ok(sc) = fs::canonicalize(&s) {
                    if sc.is_dir() && self.dest_c.starts_with(&sc) {
                        self.errors.push(format!("{}: {}", s.display(), self.msg_inside));
                        continue;
                    }
                }
                let dst = self.dest.join(name);
                // Fast path: moving inside the same filesystem is just a rename.
                if self.mode == Mode::Move && !exists(&dst) && fs::rename(&s, &dst).is_ok() {
                    self.renamed += 1;
                    continue;
                }
                let mut found = Vec::new();
                scan(&s, &dst, &mut found, &mut st.total, &mut self.errors);
                st.files_total += found.iter().filter(|e| e.kind != Kind::Dir).count();
                let batch = self.batches;
                self.work.extend(found.into_iter().map(|e| Entry { batch, ..e }));
            }
        }
        st.report(true);
    }
}

/// A name in `dst`'s folder to write into before replacing `dst`.
fn part_path(dst: &Path) -> PathBuf {
    let dir = dst.parent().unwrap_or(Path::new("."));
    (0..)
        .map(|n| dir.join(format!(".ferry-part-{}-{n}", std::process::id())))
        .find(|p| !exists(p))
        .expect("an unused name")
}

/// Waits until the folder entry for `path` is on disk. Some filesystems cannot
/// sync a folder, so errors are ignored: the file data is synced separately.
fn sync_parent(path: &Path) {
    if let Some(d) = path.parent() {
        let _ = fs::File::open(d).and_then(|d| d.sync_all());
    }
}

/// How often a move forces data to disk, so progress stays truthful.
const SYNC_EVERY: u64 = 64 * 1024 * 1024;

struct CopyOpts {
    /// `dst` exists: keep it until the new copy is complete.
    replace: bool,
    /// Moving: the source will be deleted, so the copy must really be on disk.
    durable: bool,
}

/// Like `unique_name`, for folders: a dot is not an extension.
fn unique_dir(p: &Path, label: &str) -> PathBuf {
    let dir = p.parent().unwrap_or(Path::new("."));
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    (1..)
        .map(|n| match n {
            1 => dir.join(format!("{name} ({label})")),
            _ => dir.join(format!("{name} ({label} {n})")),
        })
        .find(|c| !exists(c))
        .expect("an unused name")
}

/// Copies one regular file. Ok(true) = completed, Ok(false) = cancelled.
/// On cancel or error no partial file is left and a replaced file is untouched.
fn copy_file(
    src: &Path,
    dst: &Path,
    opts: CopyOpts,
    ctl: &Control,
    st: &mut State,
    intake: &mut Intake,
) -> io::Result<bool> {
    let mut r = fs::File::open(src)?;
    let out = if opts.replace { part_path(dst) } else { dst.to_path_buf() };
    // Never truncates something that appeared in the meantime.
    let mut w = fs::File::create_new(&out)?;
    st.mark = Instant::now();
    let result = (|| {
        let mut buf = vec![0u8; 4 * 1024 * 1024];
        let (mut written, mut unsynced) = (0u64, 0u64);
        loop {
            if ctl.cancelled() {
                return Ok(false);
            }
            if ctl.wait_if_paused() {
                st.samples.clear();
                st.speed = 0.0;
                st.mark = Instant::now();
                if ctl.cancelled() {
                    continue;
                }
            }
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            written += n as u64;
            unsynced += n as u64;
            if opts.durable && unsynced >= SYNC_EVERY {
                w.sync_data()?;
                unsynced = 0;
            }
            st.done += n as u64;
            st.copied += n as u64;
            st.tick();
            intake.pull(ctl, st);
            // Looking through newly added folders is not copying.
            st.mark = Instant::now();
            st.report(false);
        }
        w.flush()?;
        let md = r.metadata()?;
        let _ = w.set_permissions(md.permissions());
        if let Ok(m) = md.modified() {
            let _ = w.set_modified(m);
        }
        if opts.durable {
            w.sync_all()?;
            if written != md.len() {
                return Err(io::Error::other(intake.msg_changed.clone()));
            }
        }
        if opts.replace {
            fs::rename(&out, dst)?;
        }
        if opts.durable {
            sync_parent(dst);
        }
        // The final flush counts too.
        st.tick();
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(&out);
    }
    result
}

pub struct Job {
    pub queue: Arc<Queue>,
    pub dest: PathBuf,
    pub mode: Mode,
    /// Suffix label for "keep both" names, already translated.
    pub copy_label: String,
    /// Error text for "destination inside source", already translated.
    pub msg_inside: String,
    pub msg_is_dir: String,
    pub msg_changed: String,
}

pub fn run(job: Job, ctl: Arc<Control>, tx: async_channel::Sender<Msg>) {
    let start = Instant::now();
    let _ = tx.send_blocking(Msg::Scanning);
    let mut st = State {
        done: 0,
        total: 0,
        files_done: 0,
        files_total: 0,
        current: String::new(),
        samples: VecDeque::new(),
        speed: 0.0,
        last_report: Instant::now() - Duration::from_secs(1),
        copied: 0,
        busy: Duration::ZERO,
        mark: Instant::now(),
        tx: tx.clone(),
    };
    let mut intake = Intake {
        queue: job.queue.clone(),
        mode: job.mode,
        dest: job.dest.clone(),
        dest_c: fs::canonicalize(&job.dest).unwrap_or_else(|_| job.dest.clone()),
        msg_inside: job.msg_inside.clone(),
        msg_changed: job.msg_changed.clone(),
        work: VecDeque::new(),
        seen: HashSet::new(),
        batches: 0,
        renamed: 0,
        errors: Vec::new(),
    };
    intake.pull(&ctl, &mut st);
    st.report(true);

    let mut cancelled = ctl.cancelled();
    // "Apply to all" covers the batch it was chosen for, not later drops.
    let mut remembered: Option<(usize, Decision)> = None;
    let mut dirs_to_clean: Vec<PathBuf> = Vec::new();
    let mut copied_files = 0usize;
    let mut failed_dirs: Vec<PathBuf> = Vec::new();
    // Folders the user agreed to merge: their subfolders are not asked again.
    let mut merged: Vec<(usize, PathBuf)> = Vec::new();
    let mut remembered_dir: Option<(usize, Decision)> = None;

    loop {
        if cancelled || ctl.cancelled() {
            cancelled = true;
            break;
        }
        intake.pull(&ctl, &mut st);
        let Some(e) = intake.work.pop_front() else {
            if intake.queue.close_if_empty() {
                break;
            }
            continue;
        };
        // Skip everything below a directory that could not be created.
        if failed_dirs.iter().any(|d| e.src.starts_with(d)) {
            continue;
        }
        st.current = e
            .src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        if e.kind == Kind::Dir {
            if exists(&e.dst) && !e.dst.is_dir() {
                intake.errors.push(format!("{}: {}", e.dst.display(), job.msg_is_dir));
                failed_dirs.push(e.src.clone());
                continue;
            }
            let mut target = e.dst.clone();
            let inside_merged = merged.iter().any(|(b, d)| *b == e.batch && e.src.starts_with(d));
            if exists(&target) && !inside_merged {
                let below = |x: &Entry| x.batch == e.batch && x.src.starts_with(&e.src);
                let decision = if same_file(&e.src, &target) {
                    // Onto itself: duplicate the folder (copy) or do nothing (move).
                    if job.mode == Mode::Copy {
                        Decision::KeepBoth
                    } else {
                        Decision::Skip
                    }
                } else if let Some((_, d)) = remembered_dir.filter(|r| r.0 == e.batch) {
                    d
                } else {
                    let (rtx, rrx) = mpsc::channel();
                    let _ = tx.send_blocking(Msg::Conflict {
                        name: st.current.clone(),
                        folder: true,
                        reply: rtx,
                    });
                    let (d, all) = rrx.recv().unwrap_or((Decision::Cancel, false));
                    st.samples.clear();
                    if all && d != Decision::Cancel {
                        remembered_dir = Some((e.batch, d));
                    }
                    d
                };
                match decision {
                    Decision::Cancel => {
                        cancelled = true;
                        break;
                    }
                    Decision::Skip => {
                        // Everything inside is left where it is.
                        intake.work.retain(|x| {
                            if !below(x) {
                                return true;
                            }
                            st.done += x.size;
                            st.files_done += usize::from(x.kind != Kind::Dir);
                            false
                        });
                        st.report(false);
                        continue;
                    }
                    Decision::KeepBoth => {
                        target = unique_dir(&target, &job.copy_label);
                        for x in intake.work.iter_mut().filter(|x| below(x)) {
                            if let Ok(rest) = x.src.strip_prefix(&e.src) {
                                x.dst = target.join(rest);
                            }
                        }
                    }
                    // Never deletes the existing folder.
                    Decision::Merge | Decision::Replace => merged.push((e.batch, e.src.clone())),
                }
            }
            if let Err(err) = fs::create_dir_all(&target) {
                intake.errors.push(format!("{}: {err}", target.display()));
                failed_dirs.push(e.src.clone());
                continue;
            }
            if job.mode == Mode::Move {
                sync_parent(&target);
                dirs_to_clean.push(e.src.clone());
            }
            continue;
        }

        let mut dst = e.dst.clone();
        let mut replace = false;
        if exists(&dst) {
            let decision = if same_file(&e.src, &dst) {
                // Copying a file onto itself: keep both (copy) or do nothing (move).
                if job.mode == Mode::Copy {
                    Decision::KeepBoth
                } else {
                    Decision::Skip
                }
            } else if dst.is_dir() {
                intake.errors.push(format!("{}: {}", dst.display(), job.msg_is_dir));
                continue;
            } else if let Some((_, d)) = remembered.filter(|r| r.0 == e.batch) {
                d
            } else {
                let (rtx, rrx) = mpsc::channel();
                let _ = tx.send_blocking(Msg::Conflict {
                    name: st.current.clone(),
                    folder: false,
                    reply: rtx,
                });
                let (d, all) = rrx.recv().unwrap_or((Decision::Cancel, false));
                st.samples.clear();
                if all && d != Decision::Cancel {
                    remembered = Some((e.batch, d));
                }
                d
            };
            match decision {
                Decision::Cancel => {
                    cancelled = true;
                    break;
                }
                Decision::Skip => {
                    st.done += e.size;
                    st.files_done += 1;
                    st.report(false);
                    continue;
                }
                Decision::KeepBoth => dst = unique_name(&dst, &job.copy_label),
                // The old file stays until the new one is complete.
                Decision::Replace => replace = true,
                // Not offered for files.
                Decision::Merge => continue,
            }
        }

        match e.kind {
            Kind::Link => {
                let res = fs::read_link(&e.src).and_then(|t| {
                    if !replace {
                        return std::os::unix::fs::symlink(t, &dst);
                    }
                    let part = part_path(&dst);
                    std::os::unix::fs::symlink(t, &part)?;
                    fs::rename(&part, &dst).inspect_err(|_| {
                        let _ = fs::remove_file(&part);
                    })
                });
                match res {
                    Ok(()) => {
                        if job.mode == Mode::Move {
                            sync_parent(&dst);
                            let _ = fs::remove_file(&e.src);
                        }
                        copied_files += 1;
                    }
                    Err(err) => intake.errors.push(format!("{}: {err}", e.src.display())),
                }
                st.files_done += 1;
            }
            Kind::File => match copy_file(
                &e.src,
                &dst,
                CopyOpts { replace, durable: job.mode == Mode::Move },
                &ctl,
                &mut st,
                &mut intake,
            ) {
                Ok(true) => {
                    if job.mode == Mode::Move {
                        if let Err(err) = fs::remove_file(&e.src) {
                            intake.errors.push(format!("{}: {err}", e.src.display()));
                        }
                    }
                    copied_files += 1;
                    st.files_done += 1;
                    st.report(true);
                }
                Ok(false) => {
                    cancelled = true;
                    break;
                }
                Err(err) => {
                    intake.errors.push(format!("{}: {err}", e.src.display()));
                    st.files_done += 1;
                }
            },
            Kind::Dir => {}
        }
    }

    // Move: remove source directories that are now empty (deepest first).
    if job.mode == Mode::Move && !cancelled {
        for d in dirs_to_clean.iter().rev() {
            let _ = fs::remove_dir(d);
        }
    }

    // After a cancel nothing may be added to this job any more.
    while !intake.queue.close_if_empty() {
        intake.queue.take();
    }
    st.report(true);
    let _ = tx.send_blocking(Msg::Finished {
        errors: intake.errors,
        cancelled,
        bytes: st.done,
        files: copied_files + intake.renamed,
        elapsed: start.elapsed(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_added_while_running() {
        let root = std::env::temp_dir().join(format!("ferry-test-{}", std::process::id()));
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        for n in ["a", "b"] {
            fs::write(src.join(n), format!("new {n}")).unwrap();
            fs::write(dst.join(n), "old").unwrap();
        }
        let queue = Queue::new();
        assert!(queue.add(vec![src.join("a")]));
        let (tx, rx) = async_channel::unbounded();
        let job = Job {
            queue: queue.clone(),
            dest: dst.clone(),
            mode: Mode::Copy,
            copy_label: "copy".into(),
            msg_inside: "inside".into(),
            msg_is_dir: "is dir".into(),
            msg_changed: "changed".into(),
        };
        let t = std::thread::spawn(move || run(job, Control::new(), tx));
        let mut conflicts = 0;
        loop {
            match rx.recv_blocking().unwrap() {
                Msg::Conflict { reply, .. } => {
                    conflicts += 1;
                    if conflicts == 1 {
                        // dropped while the job is busy
                        assert!(queue.add(vec![src.join("b"), src.join("a")]));
                    }
                    reply.send((Decision::Replace, true)).unwrap();
                }
                Msg::Finished { errors, files, .. } => {
                    assert!(errors.is_empty(), "{errors:?}");
                    assert_eq!(files, 2);
                    break;
                }
                _ => {}
            }
        }
        t.join().unwrap();
        assert_eq!(conflicts, 2, "apply-to-all must not carry over to a new drop");
        assert_eq!(fs::read_to_string(dst.join("b")).unwrap(), "new b");
        assert!(!queue.add(vec![src.join("a")]), "closed after the job ends");
        fs::remove_dir_all(&root).unwrap();
    }

    /// Runs one job over `src/f` -> `dst/f` (which already holds "old"),
    /// answering Replace; `before_reply` runs while the conflict is open.
    fn replace_one(tag: &str, mode: Mode, before_reply: impl Fn(&Path, &Control)) -> (PathBuf, Vec<String>) {
        let root = std::env::temp_dir().join(format!("ferry-{tag}-{}", std::process::id()));
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("f"), "new").unwrap();
        fs::write(dst.join("f"), "old").unwrap();
        let queue = Queue::new();
        queue.add(vec![src.join("f")]);
        let (tx, rx) = async_channel::unbounded();
        let job = Job {
            queue,
            dest: dst,
            mode,
            copy_label: "copy".into(),
            msg_inside: "inside".into(),
            msg_is_dir: "is dir".into(),
            msg_changed: "changed".into(),
        };
        let ctl = Control::new();
        let c = ctl.clone();
        let t = std::thread::spawn(move || run(job, c, tx));
        let errors = loop {
            match rx.recv_blocking().unwrap() {
                Msg::Conflict { reply, .. } => {
                    before_reply(&src.join("f"), &ctl);
                    reply.send((Decision::Replace, false)).unwrap();
                }
                Msg::Finished { errors, .. } => break errors,
                _ => {}
            }
        };
        t.join().unwrap();
        (root, errors)
    }

    fn names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn check(root: PathBuf, dst_content: &str, source_left: bool) {
        assert_eq!(fs::read_to_string(root.join("dst/f")).unwrap(), dst_content);
        assert_eq!(names(&root.join("dst")), ["f"], "no partial file left");
        assert_eq!(root.join("src/f").exists(), source_left);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_replaces_then_removes_source() {
        let (root, errors) = replace_one("move", Mode::Move, |_, _| {});
        assert!(errors.is_empty(), "{errors:?}");
        check(root, "new", false);
    }

    #[test]
    fn cancelled_replace_keeps_old_file() {
        let (root, _) = replace_one("cancel", Mode::Move, |_, ctl| ctl.cancel());
        check(root, "old", true);
    }

    #[test]
    fn failed_replace_keeps_old_file() {
        use std::os::unix::fs::PermissionsExt;
        // an unreadable source makes the copy fail (not when run as root)
        let (root, errors) = replace_one("fail", Mode::Copy, |src, _| {
            fs::set_permissions(src, fs::Permissions::from_mode(0)).unwrap();
        });
        assert_eq!(errors.len(), 1);
        check(root, "old", true);
    }

    /// Copies or moves `src/d` onto an existing `dst/d`, answering `answer` to
    /// the folder question; returns how many folder questions were asked.
    fn folder(tag: &str, mode: Mode, answer: Decision) -> (PathBuf, usize) {
        let root = std::env::temp_dir().join(format!("ferry-{tag}-{}", std::process::id()));
        fs::create_dir_all(root.join("src/d.v2/sub")).unwrap();
        fs::create_dir_all(root.join("dst/d.v2/sub")).unwrap();
        fs::write(root.join("src/d.v2/sub/new"), "new").unwrap();
        fs::write(root.join("dst/d.v2/sub/old"), "old").unwrap();
        let queue = Queue::new();
        queue.add(vec![root.join("src/d.v2")]);
        let (tx, rx) = async_channel::unbounded();
        let job = Job {
            queue,
            dest: root.join("dst"),
            mode,
            copy_label: "copy".into(),
            msg_inside: "inside".into(),
            msg_is_dir: "is dir".into(),
            msg_changed: "changed".into(),
        };
        let t = std::thread::spawn(move || run(job, Control::new(), tx));
        let mut asked = 0;
        loop {
            match rx.recv_blocking().unwrap() {
                Msg::Conflict { folder, reply, .. } => {
                    assert!(folder);
                    asked += 1;
                    reply.send((answer, false)).unwrap();
                }
                Msg::Finished { errors, .. } => {
                    assert!(errors.is_empty(), "{errors:?}");
                    break;
                }
                _ => {}
            }
        }
        t.join().unwrap();
        (root, asked)
    }

    #[test]
    fn merge_asks_once_and_keeps_both_contents() {
        let (root, asked) = folder("merge", Mode::Move, Decision::Merge);
        assert_eq!(asked, 1, "subfolders are part of the merge");
        assert!(root.join("dst/d.v2/sub/old").exists());
        assert!(root.join("dst/d.v2/sub/new").exists());
        assert!(!root.join("src/d.v2").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn skipped_folder_is_left_alone() {
        let (root, _) = folder("skipdir", Mode::Move, Decision::Skip);
        assert!(!root.join("dst/d.v2/sub/new").exists());
        assert!(root.join("src/d.v2/sub/new").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keep_both_folders() {
        let (root, _) = folder("bothdir", Mode::Copy, Decision::KeepBoth);
        assert!(root.join("dst/d.v2 (copy)/sub/new").exists());
        assert!(!root.join("dst/d.v2/sub/new").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
