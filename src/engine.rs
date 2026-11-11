//! Copy / move engine. Runs on a worker thread and talks to the UI through
//! an async channel. Supports pause, cancel, conflict decisions and progress.
use std::collections::VecDeque;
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
}

pub enum Msg {
    Scanning,
    Progress(Progress),
    Conflict {
        name: String,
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
    tx: async_channel::Sender<Msg>,
}

impl State {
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
        let _ = self.tx.send_blocking(Msg::Progress(Progress {
            done: self.done,
            total: self.total,
            files_done: self.files_done,
            files_total: self.files_total,
            current: self.current.clone(),
            speed,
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
        });
    } else if md.is_dir() {
        out.push(Entry {
            src: src.into(),
            dst: dst.into(),
            kind: Kind::Dir,
            size: 0,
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

/// Copies one regular file. Ok(true) = completed, Ok(false) = cancelled.
fn copy_file(
    src: &Path,
    dst: &Path,
    ctl: &Control,
    st: &mut State,
) -> io::Result<bool> {
    let mut r = fs::File::open(src)?;
    let mut w = fs::File::create(dst)?;
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        if ctl.cancelled() {
            drop(w);
            let _ = fs::remove_file(dst);
            return Ok(false);
        }
        if ctl.wait_if_paused() {
            st.samples.clear();
            st.speed = 0.0;
            if ctl.cancelled() {
                continue;
            }
        }
        let n = match r.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                drop(w);
                let _ = fs::remove_file(dst);
                return Err(e);
            }
        };
        if n == 0 {
            break;
        }
        if let Err(e) = w.write_all(&buf[..n]) {
            drop(w);
            let _ = fs::remove_file(dst);
            return Err(e);
        }
        st.done += n as u64;
        st.report(false);
    }
    w.flush()?;
    if let Ok(md) = r.metadata() {
        let _ = w.set_permissions(md.permissions());
        if let Ok(m) = md.modified() {
            let _ = w.set_modified(m);
        }
    }
    Ok(true)
}

pub struct Job {
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
    pub mode: Mode,
    /// Suffix label for "keep both" names, already translated.
    pub copy_label: String,
    /// Error text for "destination inside source", already translated.
    pub msg_inside: String,
    pub msg_is_dir: String,
}

pub fn run(job: Job, ctl: Arc<Control>, tx: async_channel::Sender<Msg>) {
    let start = Instant::now();
    let _ = tx.send_blocking(Msg::Scanning);
    let mut errors: Vec<String> = Vec::new();
    let mut entries: Vec<Entry> = Vec::new();
    let mut total = 0u64;
    let mut renamed_items = 0usize;
    let dest_c = fs::canonicalize(&job.dest).unwrap_or_else(|_| job.dest.clone());

    for s in &job.sources {
        if ctl.cancelled() {
            break;
        }
        let Some(name) = s.file_name() else { continue };
        if let Ok(sc) = fs::canonicalize(s) {
            if sc.is_dir() && dest_c.starts_with(&sc) {
                errors.push(format!("{}: {}", s.display(), job.msg_inside));
                continue;
            }
        }
        let dst = job.dest.join(name);
        // Fast path: moving inside the same filesystem is just a rename.
        if job.mode == Mode::Move && !exists(&dst) && fs::rename(s, &dst).is_ok() {
            renamed_items += 1;
            continue;
        }
        scan(s, &dst, &mut entries, &mut total, &mut errors);
    }

    let files_total = entries.iter().filter(|e| e.kind != Kind::Dir).count();
    let mut st = State {
        done: 0,
        total,
        files_done: 0,
        files_total,
        current: String::new(),
        samples: VecDeque::new(),
        speed: 0.0,
        last_report: Instant::now() - Duration::from_secs(1),
        tx: tx.clone(),
    };
    st.report(true);

    let mut cancelled = ctl.cancelled();
    let mut remembered: Option<Decision> = None;
    let mut dirs_to_clean: Vec<PathBuf> = Vec::new();
    let mut copied_files = 0usize;
    let mut failed_dirs: Vec<PathBuf> = Vec::new();

    for e in &entries {
        if cancelled || ctl.cancelled() {
            cancelled = true;
            break;
        }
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
                errors.push(format!("{}: {}", e.dst.display(), job.msg_is_dir));
                failed_dirs.push(e.src.clone());
                continue;
            }
            if let Err(err) = fs::create_dir_all(&e.dst) {
                errors.push(format!("{}: {err}", e.dst.display()));
                failed_dirs.push(e.src.clone());
                continue;
            }
            if job.mode == Mode::Move {
                dirs_to_clean.push(e.src.clone());
            }
            continue;
        }

        let mut dst = e.dst.clone();
        if exists(&dst) {
            let decision = if same_file(&e.src, &dst) {
                // Copying a file onto itself: keep both (copy) or do nothing (move).
                if job.mode == Mode::Copy {
                    Decision::KeepBoth
                } else {
                    Decision::Skip
                }
            } else if dst.is_dir() {
                errors.push(format!("{}: {}", dst.display(), job.msg_is_dir));
                continue;
            } else if let Some(d) = remembered {
                d
            } else {
                let (rtx, rrx) = mpsc::channel();
                let _ = tx.send_blocking(Msg::Conflict {
                    name: st.current.clone(),
                    reply: rtx,
                });
                let (d, all) = rrx.recv().unwrap_or((Decision::Cancel, false));
                st.samples.clear();
                if all && d != Decision::Cancel {
                    remembered = Some(d);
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
                Decision::Replace => {
                    let _ = fs::remove_file(&dst);
                }
            }
        }

        match e.kind {
            Kind::Link => {
                let res = fs::read_link(&e.src).and_then(|t| std::os::unix::fs::symlink(t, &dst));
                match res {
                    Ok(()) => {
                        if job.mode == Mode::Move {
                            let _ = fs::remove_file(&e.src);
                        }
                        copied_files += 1;
                    }
                    Err(err) => errors.push(format!("{}: {err}", e.src.display())),
                }
                st.files_done += 1;
            }
            Kind::File => match copy_file(&e.src, &dst, &ctl, &mut st) {
                Ok(true) => {
                    if job.mode == Mode::Move {
                        if let Err(err) = fs::remove_file(&e.src) {
                            errors.push(format!("{}: {err}", e.src.display()));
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
                    errors.push(format!("{}: {err}", e.src.display()));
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

    st.report(true);
    let _ = tx.send_blocking(Msg::Finished {
        errors,
        cancelled,
        bytes: st.done,
        files: copied_files + renamed_items,
        elapsed: start.elapsed(),
    });
}
