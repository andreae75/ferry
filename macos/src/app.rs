//! The window. All the decisions live in `ferry_core`; this shows them.
//!
//! Every tenth of a second `tick` reads what the engine reported, queues what
//! can be queued, starts the next operation and refreshes the window. A question
//! (existing item, overlap, stop all) is asked with a native alert, outside any
//! borrow of the state, and its answer goes back to the scheduler.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ferry_core::clash::Clash;
use ferry_core::engine::{self, Control, Decision, Mode, Msg, Progress};
use ferry_core::model::{Adding, Scheduler, Step, human_bytes, human_time};
use ferry_core::po::Catalog;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationDelegate, NSApplicationTerminateReply,
    NSBackingStoreType, NSButton, NSColor, NSControlStateValueOn, NSFont, NSLayoutAttribute,
    NSLayoutConstraintOrientation, NSLineBreakMode, NSProgressIndicator, NSProgressIndicatorStyle,
    NSScrollView, NSStackView, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSEdgeInsets, NSNotification, NSPoint, NSRect, NSSize, NSURL};
use rustbox::mac::{self as rb, Barra, Bersaglio, Voce, ns};

use crate::graph::{COLUMNS, Graph};

const WIDTH: f64 = 480.0;
const MARGIN: f64 = 16.0;
const GRAPH_H: f64 = 80.0;

/// One `ferry copy|move [--to FOLDER] FILE...` command line.
struct Params {
    mode: Mode,
    dest: Option<PathBuf>,
    sources: Vec<PathBuf>,
}

fn parse(args: &[String]) -> Option<Params> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut args = args.iter();
    let mode = match args.next().map(String::as_str) {
        Some("copy") => Mode::Copy,
        Some("move") => Mode::Move,
        _ => return None,
    };
    let mut dest = None;
    let mut sources = Vec::new();
    while let Some(a) = args.next() {
        if a == "--to" {
            dest = args.next().map(|d| cwd.join(d));
        } else if let Some(d) = a.strip_prefix("--to=") {
            dest = Some(cwd.join(d));
        } else {
            sources.push(cwd.join(a));
        }
    }
    (!sources.is_empty()).then_some(Params { mode, dest, sources })
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Primary,
    Secondary,
    Skip,
    Close,
}

/// A question waiting for the user.
enum Question {
    Overlap(String),
    /// Asked while queueing.
    Existing { name: String, folder: bool },
    /// Asked by the running operation.
    Running { name: String, folder: bool, reply: mpsc::Sender<(Decision, bool)> },
    /// Files dropped with no operation to take the mode from.
    DropMode(Vec<PathBuf>),
    StopAll,
}

/// What `tick` must do outside the borrow of the state.
enum Request {
    /// id, title, text, buttons (primary first), with "Apply to all", with "Skip".
    Ask(u64, String, String, Vec<String>, bool, bool),
    Folder(Mode, Vec<PathBuf>, Option<PathBuf>),
}

/// The parts of the window that change.
struct Views {
    window: Retained<NSWindow>,
    title: Retained<NSTextField>,
    big: Retained<NSTextField>,
    pause: Retained<NSButton>,
    next: Retained<NSButton>,
    stop: Retained<NSButton>,
    graph: Retained<Graph>,
    bar: Retained<NSProgressIndicator>,
    name: Retained<NSTextField>,
    left: Retained<NSTextField>,
    items: Retained<NSTextField>,
    details: Retained<NSButton>,
    summary: Retained<NSTextField>,
    errors: Retained<NSTextField>,
    count: Retained<NSTextField>,
    queue_scroll: Retained<NSScrollView>,
    queue: Retained<NSStackView>,
    body: Retained<NSStackView>,
}

struct Ferry {
    t: Catalog,
    sched: Scheduler,
    ctl: Arc<Control>,
    engine: Option<(async_channel::Receiver<Msg>, JoinHandle<()>)>,
    paused: bool,
    progress: Option<Progress>,
    /// Speed reached at each column of the graph, up to the current progress.
    graph: Vec<f64>,
    hide_details: bool,
    started: Instant,
    /// Title, summary and errors of the last operation that ended.
    result: Option<(String, String, String)>,
    adding: VecDeque<Adding>,
    questions: VecDeque<(u64, Question)>,
    asked: u64,
    show_queue: bool,
    last: Option<(Mode, PathBuf)>,
    /// Files dropped or opened, waiting to be handled.
    dropped: Vec<PathBuf>,
    /// Folders to choose, waiting to be asked.
    folders: VecDeque<(Mode, Vec<PathBuf>)>,
    views: Views,
    target: Retained<Delegate>,
    /// What the queue list shows; rebuilt when it changes.
    queue_key: Vec<(u64, u8)>,
    /// What the window shows; resized when it changes.
    shape: u8,
}

thread_local! {
    static STATE: RefCell<Option<Ferry>> = const { RefCell::new(None) };
    /// Filled before the window exists (files opened at launch) or from the drop target.
    static INBOX: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

fn with<R>(f: impl FnOnce(&mut Ferry) -> R) -> Option<R> {
    STATE.with_borrow_mut(|s| s.as_mut().map(f))
}

impl Ferry {
    /// The mode dropped files take: that of the current or last operation.
    fn like(&self) -> Option<Mode> {
        self.sched.running.as_ref().map(|t| t.mode).or(self.last.as_ref().map(|l| l.0))
    }

    fn queue(&mut self, mode: Mode, dest: PathBuf, sources: Vec<PathBuf>) {
        self.last = Some((mode, dest.clone()));
        self.adding.push_back(self.sched.add(mode, dest, sources));
    }

    fn ask(&mut self, question: Question) {
        self.asked += 1;
        self.questions.push_back((self.asked, question));
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.ctl.set_paused(paused);
    }

    /// Cancels everything, asking first if something is waiting.
    fn stop_all(&mut self) {
        if self.sched.pending.is_empty() {
            self.ctl.cancel();
        } else {
            self.ask(Question::StopAll);
        }
    }

    /// Reads the engine, queues, starts; then says what must be asked, if anything.
    fn step(&mut self) -> Option<Request> {
        if let Some(rx) = self.engine.as_ref().map(|e| e.0.clone()) {
            let mut ended = false;
            loop {
                match rx.try_recv() {
                    Ok(msg) => {
                        if self.engine_msg(msg) {
                            ended = true;
                            break;
                        }
                    }
                    Err(async_channel::TryRecvError::Empty) => break,
                    // The engine ended without saying so: do not stay stuck.
                    Err(async_channel::TryRecvError::Closed) => {
                        self.finished(
                            vec!["the copy engine stopped unexpectedly".into()],
                            false,
                            0,
                            0,
                            Duration::ZERO,
                        );
                        ended = true;
                        break;
                    }
                }
            }
            if ended && let Some((_, thread)) = self.engine.take() {
                let _ = thread.join();
            }
        }

        let dropped = std::mem::take(&mut self.dropped);
        if !dropped.is_empty() {
            match self.like() {
                Some(mode) => self.folders.push_back((mode, dropped)),
                None => self.ask(Question::DropMode(dropped)),
            }
        }

        self.advance();

        if let Some((id, q)) = self.questions.front() {
            return Some(self.request(*id, q));
        }
        if let Some((mode, sources)) = self.folders.pop_front() {
            let start = self
                .last
                .as_ref()
                .map(|l| l.1.clone())
                .or_else(|| sources[0].parent().map(PathBuf::from));
            return Some(Request::Folder(mode, sources, start));
        }
        None
    }

    /// Queues what can be queued and starts the next operation.
    fn advance(&mut self) {
        while self.questions.is_empty() {
            let Some(adding) = self.adding.front_mut() else {
                break;
            };
            match self.sched.step(adding, &self.t) {
                Step::Done => {
                    self.adding.pop_front();
                }
                Step::Overlap { clash, operation, active } => {
                    let text = self.overlap_text(&clash, operation, active);
                    self.ask(Question::Overlap(text));
                }
                Step::Existing { name, folder } => self.ask(Question::Existing { name, folder }),
            }
        }
        if self.engine.is_some() {
            return;
        }
        let Some(job) = self.sched.start_next().map(|task| task.job(&self.t)) else {
            return;
        };
        self.ctl = Control::new();
        self.paused = false;
        self.progress = None;
        self.result = None;
        self.graph.clear();
        self.started = Instant::now();
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let ctl = self.ctl.clone();
        let thread = std::thread::spawn(move || engine::run(job, ctl, tx));
        self.engine = Some((rx, thread));
    }

    /// Handles a message of the running operation; true when it ended.
    fn engine_msg(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Scanning => {}
            Msg::Progress(p) => {
                if !self.paused && p.total > 0 && p.speed > 0.0 {
                    let column = (p.done as f64 / p.total as f64 * COLUMNS as f64).ceil() as usize;
                    let column = column.clamp(1, COLUMNS);
                    // Columns passed since the last report get the same speed.
                    if column > self.graph.len() {
                        self.graph.resize(column, p.speed);
                    } else if let Some(last) = self.graph.last_mut() {
                        *last = p.speed;
                    }
                }
                self.progress = Some(p);
            }
            Msg::Conflict { name, folder, reply } => match self.sched.known_answer(folder) {
                Some(answer) => {
                    let _ = reply.send(answer);
                }
                None => {
                    // Before any question about what is still being queued.
                    self.asked += 1;
                    self.questions.push_front((self.asked, Question::Running { name, folder, reply }));
                }
            },
            Msg::Finished { errors, cancelled, bytes, files, elapsed } => {
                self.finished(errors, cancelled, bytes, files, elapsed);
                return true;
            }
        }
        false
    }

    fn finished(&mut self, errors: Vec<String>, cancelled: bool, bytes: u64, files: usize, elapsed: Duration) {
        let t = &self.t;
        let n = errors.len() as u32;
        let title = if cancelled {
            t.tr("Cancelled")
        } else if n == 0 {
            t.tr("Completed")
        } else {
            t.trn("Completed with {n} error", "Completed with {n} errors", n, &[("n", n.to_string())])
        };
        let summary = t.trf(
            "{files} files, {size} in {time} (average {speed}/s)",
            &[
                ("files", files.to_string()),
                ("size", human_bytes(bytes as f64)),
                ("time", human_time(elapsed, t)),
                ("speed", human_bytes(bytes as f64 / elapsed.as_secs_f64().max(0.001))),
            ],
        );
        let detail = errors.iter().take(6).cloned().collect::<Vec<_>>().join("\n");
        self.result = Some((title, summary, detail));
        self.progress = None;
        // A question of the ended operation has no one left to answer.
        self.questions.retain(|q| !matches!(q.1, Question::Running { .. }));
        self.sched.finish(errors, cancelled);
    }

    fn overlap_text(&self, clash: &Clash, operation: String, active: bool) -> String {
        let t = &self.t;
        let (id, a, b) = match clash {
            Clash::SameSource(a, b) => ("“{a}” is already part of this operation.", a, b),
            Clash::InsideSource(a, b) => {
                ("“{a}” is inside “{b}”, which this operation is already handling.", a, b)
            }
            Clash::ContainsSource(a, b) => {
                ("“{a}” contains “{b}”, which this operation is already handling.", a, b)
            }
            Clash::SourceIsTarget(a, b) => (
                "“{a}” is still being written to “{b}” by this operation: it may be incomplete.",
                a,
                b,
            ),
            Clash::TargetIsSource(a, b) => {
                ("Writing to “{a}” touches “{b}”, which this operation is reading.", a, b)
            }
            Clash::SameTarget(a, b) => ("This operation is already writing “{a}”.", a, b),
        };
        let why = t.trf(id, &[("a", a.display().to_string()), ("b", b.display().to_string())]);
        let which = if active { "Running operation: {op}" } else { "Waiting operation: {op}" };
        let note = t.tr(
            "If you queue it anyway it runs after the others: files may already have been moved, or you may get conflicts.",
        );
        format!("{why}\n\n{}\n\n{note}", t.trf(which, &[("op", operation)]))
    }

    /// The alert for a question: title, text and buttons, primary first.
    fn request(&self, id: u64, question: &Question) -> Request {
        let t = &self.t;
        match question {
            Question::Overlap(text) => Request::Ask(
                id,
                t.tr("This folder is already in the queue"),
                text.clone(),
                vec![t.tr("Queue anyway"), t.tr("Do not add")],
                false,
                false,
            ),
            Question::Existing { name, folder } | Question::Running { name, folder, .. } => {
                let (title, body, primary) = if *folder {
                    (
                        "Folder already exists",
                        "A folder named “{name}” already exists in the destination. Merging adds the contents to it and asks before replacing any file.",
                        "Merge",
                    )
                } else {
                    (
                        "File already exists",
                        "“{name}” already exists in the destination folder. What do you want to do?",
                        "Replace",
                    )
                };
                Request::Ask(
                    id,
                    t.tr(title),
                    t.trf(body, &[("name", name.clone())]),
                    vec![t.tr(primary), t.tr("Keep both"), t.tr("Skip"), t.tr("Cancel")],
                    true,
                    true,
                )
            }
            Question::DropMode(sources) => Request::Ask(
                id,
                "Ferry".into(),
                sources.iter().map(|s| s.display().to_string()).collect::<Vec<_>>().join("\n"),
                vec![t.tr("Copy"), t.tr("Move"), t.tr("Cancel")],
                false,
                false,
            ),
            Question::StopAll => Request::Ask(
                id,
                t.tr("Stop all operations?"),
                t.tr("The current operation and the queued ones are cancelled."),
                vec![t.tr("Stop all"), t.tr("Keep running")],
                false,
                false,
            ),
        }
    }

    fn answer(&mut self, id: u64, choice: Choice, all: bool) {
        let Some(i) = self.questions.iter().position(|q| q.0 == id) else {
            return;
        };
        let Some((_, question)) = self.questions.remove(i) else {
            return;
        };
        let decision = |folder: bool| match choice {
            Choice::Primary if folder => Decision::Merge,
            Choice::Primary => Decision::Replace,
            Choice::Secondary => Decision::KeepBoth,
            Choice::Skip => Decision::Skip,
            Choice::Close => Decision::Cancel,
        };
        match question {
            Question::Overlap(_) => {
                if let Some(adding) = self.adding.front_mut() {
                    self.sched.answer_overlap(adding, choice == Choice::Primary);
                }
            }
            Question::Existing { folder, .. } => {
                if let Some(adding) = self.adding.front_mut() {
                    self.sched.answer_existing(adding, folder, decision(folder), all);
                }
            }
            Question::Running { folder, reply, .. } => {
                let d = decision(folder);
                self.sched.answered(folder, d, all);
                let _ = reply.send((d, all));
            }
            Question::DropMode(sources) => match choice {
                Choice::Primary => self.folders.push_back((Mode::Copy, sources)),
                Choice::Secondary => self.folders.push_back((Mode::Move, sources)),
                _ => {}
            },
            Question::StopAll => {
                if choice == Choice::Primary {
                    self.sched.pending.clear();
                    self.ctl.cancel();
                }
            }
        }
    }

    /// Brings the window up to date with the state.
    fn show(&mut self) {
        let t = &self.t;
        let v = &self.views;
        let running = self.sched.running.as_ref();
        let busy = running.is_some();
        let fraction = self
            .progress
            .as_ref()
            .filter(|p| p.total > 0)
            .map_or(0.0, |p| (p.done as f64 / p.total as f64).min(1.0));
        let percent = t.trf("{p}% complete", &[("p", ((fraction * 100.0) as u32).to_string())]);
        v.window.setTitle(&ns(if busy { &percent } else { "Ferry" }));

        let title = match (running, &self.result) {
            (Some(_), _) if self.paused => t.tr("Paused"),
            (Some(task), _) => task.running_title(t),
            (None, Some(r)) => r.0.clone(),
            (None, None) => "Ferry".to_string(),
        };
        set_text(&v.title, &title);
        let big = if busy && !self.paused {
            percent
        } else if busy {
            t.tr("Paused")
        } else {
            String::new()
        };
        set_text(&v.big, &big);

        let (icon, tip) = if self.paused { ("play.fill", t.tr("Resume")) } else { ("pause.fill", t.tr("Pause")) };
        if let Some(i) = rb::simbolo(icon, &tip) {
            v.pause.setImage(Some(&i));
        }
        v.pause.setToolTip(Some(&ns(&tip)));
        v.pause.setEnabled(busy);
        v.next.setEnabled(busy && !self.sched.pending.is_empty());
        v.stop.setEnabled(busy);

        // While an operation runs the progress area stays, even before its first
        // report: with many small files queued it would otherwise vanish between
        // one and the next, and everything below it would jump.
        let progress_area = busy || self.progress.is_some();
        let p = self.progress.as_ref();
        v.bar.setHidden(!progress_area || !self.hide_details);
        v.bar.setDoubleValue(fraction);
        for view in [&*v.graph as &NSView, &v.name, &v.left, &v.items] {
            view.setHidden(!progress_area || self.hide_details);
        }
        v.details.setHidden(!progress_area);
        if progress_area && !self.hide_details {
            v.graph.set(&self.graph, fraction);
            set_text(&v.name, &format!("{}:  {}", t.tr("Name"), p.map_or("", |p| p.current.as_str())));
            let left = p.filter(|p| p.average > 0.0 && !self.paused).map_or_else(String::new, |p| {
                let secs = p.total.saturating_sub(p.done) as f64 / p.average;
                human_time(Duration::from_secs_f64(secs), t)
            });
            set_text(&v.left, &format!("{}:  {left}", t.tr("Time remaining")));
            let items = p.map_or_else(String::new, |p| {
                format!(
                    "{} ({})",
                    p.files_total.saturating_sub(p.files_done),
                    human_bytes(p.total.saturating_sub(p.done) as f64)
                )
            });
            set_text(&v.items, &format!("{}:  {items}", t.tr("Items remaining")));
            let speed = p
                .filter(|p| p.speed > 0.0 && !self.paused)
                .map(|p| t.trf("Speed: {s}/s", &[("s", human_bytes(p.speed))]));
            v.graph.setToolTip(speed.as_deref().map(ns).as_deref());
        }
        let (icon, label) = if self.hide_details {
            ("plus", t.tr("More details"))
        } else {
            ("minus", t.tr("Fewer details"))
        };
        v.details.setTitle(&ns(&label));
        if let Some(i) = rb::simbolo(icon, &label) {
            v.details.setImage(Some(&i));
        }

        let result = (!progress_area).then_some(self.result.as_ref()).flatten();
        v.summary.setHidden(result.is_none());
        v.errors.setHidden(result.is_none_or(|r| r.2.is_empty()));
        if let Some((_, summary, errors)) = result {
            set_text(&v.summary, summary);
            set_text(&v.errors, errors);
        }

        let queued = self.sched.pending.len() as u32 + u32::from(busy);
        v.count.setHidden(queued == 0);
        if queued > 0 {
            let mut line =
                t.trn("{n} operation in the queue", "{n} operations in the queue", queued, &[("n", queued.to_string())]);
            if let Some(next) = self.sched.pending.front() {
                line.push('\n');
                line.push_str(&t.trf("Next: {op}", &[("op", next.list_title(t))]));
            }
            set_text(&v.count, &line);
        }

        v.queue_scroll.setHidden(!self.show_queue);
        let errors_shown = result.is_some_and(|r| !r.2.is_empty());
        if self.show_queue {
            self.fill_queue();
        }

        // The window is as tall as what there is to show, and only resizes when
        // this changes, so a size chosen by hand is otherwise left alone.
        let shape = if self.show_queue {
            1
        } else if !progress_area {
            if errors_shown { 2 } else { 3 }
        } else if self.hide_details {
            4
        } else {
            5
        };
        if shape != self.shape {
            self.shape = shape;
            let v = &self.views;
            v.body.layoutSubtreeIfNeeded();
            let mut height = v.body.fittingSize().height + 2.0 * MARGIN;
            if self.show_queue {
                height = height.max(600.0);
            }
            v.window.setContentSize(NSSize::new(WIDTH, height));
        }
    }

    /// Position 0 is the current operation, then the waiting ones; finished
    /// ones come first.
    fn fill_queue(&mut self) {
        let mut key: Vec<(u64, u8)> = (0..self.sched.finished.len() as u64).map(|i| (i, 0)).collect();
        if let Some(task) = &self.sched.running {
            key.push((task.id, 1 + u8::from(self.paused)));
        }
        key.extend(self.sched.pending.iter().map(|task| (task.id, 3)));
        if key == self.queue_key {
            return;
        }
        self.queue_key = key;
        let t = &self.t;
        let mtm = self.target.mtm();
        let list = &self.views.queue;
        rb::svuota(list);
        let operation = |mode: Mode| t.tr(if mode == Mode::Copy { "Copy" } else { "Move" });
        let d: Option<&AnyObject> = Some(&self.target);
        for f in &self.sched.finished {
            let state = if f.cancelled {
                t.tr("Cancelled")
            } else if f.errors.is_empty() {
                t.tr("Completed")
            } else {
                f.errors[0].clone()
            };
            let text = format!("{}\n→ {}\n{state}", f.source.display(), f.dest.display());
            let r = row(mtm, "✓", &operation(f.mode), &text, false, Vec::new());
            list.addArrangedSubview(&r);
            rb::stessa_larghezza(&r, list);
        }
        if let Some(task) = &self.sched.running {
            let state = t.tr(if self.paused { "Paused" } else { "Running" });
            let text = format!("{}\n→ {}\n{state}", task.source.display(), task.dest.display());
            let r = row(mtm, "0", &operation(task.mode), &text, true, Vec::new());
            list.addArrangedSubview(&r);
            rb::stessa_larghezza(&r, list);
        }
        let count = self.sched.pending.len();
        for (i, task) in self.sched.pending.iter().enumerate() {
            let text = format!("{}\n→ {}\n{}", task.source.display(), task.dest.display(), t.tr("Waiting"));
            let id = task.id as isize;
            let up = rb::pulsante_icona(mtm, "chevron.up", &t.tr("Move up"), d, sel!(up:), id);
            up.setEnabled(i > 0);
            let down = rb::pulsante_icona(mtm, "chevron.down", &t.tr("Move down"), d, sel!(down:), id);
            down.setEnabled(i + 1 < count);
            let remove = rb::pulsante_icona(mtm, "xmark", &t.tr("Remove from queue"), d, sel!(remove:), id);
            let r = row(mtm, &(i + 1).to_string(), &operation(task.mode), &text, false, vec![up, down, remove]);
            list.addArrangedSubview(&r);
            rb::stessa_larghezza(&r, list);
        }
    }
}

fn set_text(f: &NSTextField, s: &str) {
    if f.stringValue().to_string() != s {
        f.setStringValue(&ns(s));
    }
}

/// Text that never takes a second line, so what is below it stays put.
fn one_line(mtm: MainThreadMarker, size: f64) -> Retained<NSTextField> {
    let l = rb::etichetta(mtm, "");
    l.setFont(Some(&NSFont::systemFontOfSize(size)));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    l.setContentCompressionResistancePriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    l
}

fn wrapped(mtm: MainThreadMarker, size: f64) -> Retained<NSTextField> {
    let l = rb::etichetta_a_capo(mtm, "", WIDTH - 2.0 * MARGIN);
    l.setFont(Some(&NSFont::systemFontOfSize(size)));
    l.setContentCompressionResistancePriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    l
}

/// A line of the queue: position, operation, source → destination and state, actions.
fn row(
    mtm: MainThreadMarker,
    position: &str,
    operation: &str,
    text: &str,
    current: bool,
    actions: Vec<Retained<NSButton>>,
) -> Retained<NSStackView> {
    let r = rb::pila(mtm, false, 8.0);
    r.setAlignment(NSLayoutAttribute::Top);
    r.setEdgeInsets(NSEdgeInsets { top: 6.0, left: 6.0, bottom: 6.0, right: 6.0 });
    let pos = rb::etichetta(mtm, position);
    if current {
        pos.setTextColor(Some(&NSColor::controlAccentColor()));
    }
    rb::misura(&pos, Some(22.0), None);
    let op = rb::etichetta(mtm, operation);
    rb::misura(&op, Some(70.0), None);
    let body = rb::etichetta_a_capo(mtm, text, 260.0);
    body.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    body.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    body.setContentCompressionResistancePriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    body.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    r.addArrangedSubview(&pos);
    r.addArrangedSubview(&op);
    r.addArrangedSubview(&body);
    for a in &actions {
        r.addArrangedSubview(a);
    }
    r
}

/// Asks a question with a native alert; returns the choice and "Apply to all".
fn alert(mtm: MainThreadMarker, t: &Catalog, title: &str, text: &str, buttons: &[String], apply_all: bool, skip: bool) -> (Choice, bool) {
    let a = NSAlert::new(mtm);
    a.setAlertStyle(NSAlertStyle::Warning);
    a.setMessageText(&ns(title));
    a.setInformativeText(&ns(text));
    for b in buttons {
        a.addButtonWithTitle(&ns(b));
    }
    if apply_all {
        a.setShowsSuppressionButton(true);
        if let Some(s) = a.suppressionButton() {
            s.setTitle(&ns(&t.tr("Apply to all")));
        }
    }
    let n = (a.runModal() - 1000) as usize;
    let all = apply_all && a.suppressionButton().is_some_and(|s| s.state() == NSControlStateValueOn);
    let last = buttons.len() - 1;
    let choice = match n {
        0 => Choice::Primary,
        _ if n >= last => Choice::Close,
        1 => Choice::Secondary,
        2 if skip => Choice::Skip,
        _ => Choice::Close,
    };
    // A two-button question has no secondary choice: its second button closes.
    let choice = if buttons.len() == 2 && n == 1 { Choice::Close } else { choice };
    (choice, all)
}

fn tick(mtm: MainThreadMarker) {
    let inbox = INBOX.with_borrow_mut(std::mem::take);
    with(|f| f.dropped.extend(inbox));
    // Each question is asked outside the borrow: the alert runs its own loop.
    for _ in 0..20 {
        let Some(Some(request)) = with(Ferry::step) else { break };
        match request {
            Request::Ask(id, title, text, buttons, apply_all, skip) => {
                let t = with(|f| std::mem::take(&mut f.t)).unwrap_or_default();
                let (choice, all) = alert(mtm, &t, &title, &text, &buttons, apply_all, skip);
                with(|f| {
                    f.t = t;
                    f.answer(id, choice, all);
                });
            }
            Request::Folder(mode, sources, _start) => {
                let t = with(|f| {
                    f.t.tr(match mode {
                        Mode::Copy => "Copy to which folder?",
                        Mode::Move => "Move to which folder?",
                    })
                })
                .unwrap_or_default();
                if let Some(dest) = rb::scegli_cartella(mtm, &t) {
                    with(|f| f.queue(mode, dest, sources));
                }
            }
        }
    }
    with(Ferry::show);
}

define_class!(
    /// The application delegate and the target of every command of the window.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerryDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _: &NSNotification) {
            build(self);
            NSApplication::sharedApplication(self.mtm()).activate();
        }

        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _: &NSApplication, urls: &NSArray<NSURL>) {
            let paths: Vec<PathBuf> = urls
                .iter()
                .filter_map(|u| u.path().map(|p| PathBuf::from(p.to_string())))
                .collect();
            INBOX.with_borrow_mut(|i| i.extend(paths));
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn last_window(&self, _: &NSApplication) -> bool {
            true
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            // The window is going: stop the copy and let it remove partial files.
            if let Some(Some((ctl, thread))) = with(|f| f.engine.take().map(|(_, th)| (f.ctl.clone(), th))) {
                ctl.cancel();
                let give_up = Instant::now() + Duration::from_secs(10);
                while !thread.is_finished() && Instant::now() < give_up {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            NSApplicationTerminateReply::TerminateNow
        }
    }

    impl Delegate {
        #[unsafe(method(tick:))]
        fn tick(&self, _: Option<&AnyObject>) {
            tick(self.mtm());
        }

        #[unsafe(method(pause:))]
        fn pause(&self, _: Option<&AnyObject>) {
            with(|f| {
                if f.sched.running.is_some() {
                    f.set_paused(!f.paused);
                }
            });
        }

        #[unsafe(method(next:))]
        fn next(&self, _: Option<&AnyObject>) {
            with(|f| f.ctl.cancel());
        }

        #[unsafe(method(stopAll:))]
        fn stop_all(&self, _: Option<&AnyObject>) {
            with(Ferry::stop_all);
        }

        #[unsafe(method(toggleQueue:))]
        fn toggle_queue(&self, _: Option<&AnyObject>) {
            with(|f| {
                f.show_queue = !f.show_queue;
                f.queue_key.clear();
                f.show();
            });
        }

        #[unsafe(method(toggleDetails:))]
        fn toggle_details(&self, _: Option<&AnyObject>) {
            with(|f| {
                f.hide_details = !f.hide_details;
                f.show();
            });
        }

        #[unsafe(method(up:))]
        fn up(&self, sender: Option<&AnyObject>) {
            let id = rb::etichetta_di(sender) as u64;
            with(|f| f.sched.move_task(id, -1));
        }

        #[unsafe(method(down:))]
        fn down(&self, sender: Option<&AnyObject>) {
            let id = rb::etichetta_di(sender) as u64;
            with(|f| f.sched.move_task(id, 1));
        }

        #[unsafe(method(remove:))]
        fn remove(&self, sender: Option<&AnyObject>) {
            let id = rb::etichetta_di(sender) as u64;
            with(|f| f.sched.remove(id));
        }

        #[unsafe(method(copyFiles:))]
        fn copy_files(&self, _: Option<&AnyObject>) {
            choose_sources(self.mtm(), Mode::Copy);
        }

        #[unsafe(method(moveFiles:))]
        fn move_files(&self, _: Option<&AnyObject>) {
            choose_sources(self.mtm(), Mode::Move);
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

/// File ▸ Copy… / Move…: pick files and folders, then the destination.
fn choose_sources(mtm: MainThreadMarker, mode: Mode) {
    let panel = objc2_app_kit::NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(true);
    if panel.runModal() != 1 {
        return;
    }
    let sources: Vec<PathBuf> = panel
        .URLs()
        .iter()
        .filter_map(|u| u.path().map(|p| PathBuf::from(p.to_string())))
        .collect();
    if !sources.is_empty() {
        with(|f| f.folders.push_back((mode, sources)));
    }
}

fn build(target: &Delegate) {
    let mtm = target.mtm();
    let lang = rb::lingua_del_mac("FERRY_LANG");
    let t = Catalog::for_locale(lang.codice());
    let d: Option<&AnyObject> = Some(target);

    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, 200.0)),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&ns("Ferry"));
    window.setContentMinSize(NSSize::new(WIDTH, 160.0));

    let title = one_line(mtm, 14.0);
    title.setFont(Some(&NSFont::boldSystemFontOfSize(14.0)));
    let big = one_line(mtm, 22.0);
    let pause = rb::pulsante_icona(mtm, "pause.fill", &t.tr("Pause"), d, sel!(pause:), 0);
    let next = rb::pulsante_icona(mtm, "forward.end.fill", &t.tr("Stop this one, go to the next"), d, sel!(next:), 0);
    let stop = rb::pulsante_icona(mtm, "xmark.circle", &t.tr("Stop all"), d, sel!(stopAll:), 0);
    let list = rb::pulsante_icona(mtm, "list.bullet", &t.tr("Show queue"), d, sel!(toggleQueue:), 0);
    let header = rb::pila(mtm, false, 10.0);
    header.addArrangedSubview(&big);
    header.addArrangedSubview(&rb::molla(mtm));
    for b in [&pause, &next, &stop, &list] {
        header.addArrangedSubview(b);
    }

    let graph = Graph::new(mtm);
    rb::misura(&graph, None, Some(GRAPH_H));
    let bar = NSProgressIndicator::new(mtm);
    bar.setStyle(NSProgressIndicatorStyle::Bar);
    bar.setIndeterminate(false);
    bar.setMinValue(0.0);
    bar.setMaxValue(1.0);
    let name = one_line(mtm, 13.0);
    let left = one_line(mtm, 13.0);
    let items = one_line(mtm, 13.0);
    let details = rb::pulsante(mtm, &t.tr("Fewer details"), Some("minus"), d, sel!(toggleDetails:));
    details.setBordered(false);
    let summary = wrapped(mtm, 13.0);
    let errors = wrapped(mtm, 12.0);
    errors.setTextColor(Some(&NSColor::systemRedColor()));
    errors.setSelectable(true);
    let count = wrapped(mtm, 12.0);
    let (queue_scroll, queue) = rb::scorrevole(mtm, 2.0);
    rb::misura(&queue_scroll, None, Some(300.0));
    let hint = wrapped(mtm, 11.0);
    hint.setStringValue(&ns(&t.tr("Drag more files here to add them")));
    hint.setTextColor(Some(&NSColor::secondaryLabelColor()));

    let body = rb::pila(mtm, true, 6.0);
    body.setAlignment(NSLayoutAttribute::Leading);
    for v in [
        &*title as &NSView,
        &header,
        &graph,
        &bar,
        &name,
        &left,
        &items,
        &details,
        &summary,
        &errors,
        &count,
        &queue_scroll,
        &hint,
    ] {
        body.addArrangedSubview(v);
    }
    for v in [&*title as &NSView, &header, &graph, &bar, &name, &left, &items, &summary, &errors, &count, &queue_scroll, &hint] {
        rb::stessa_larghezza(v, &body);
    }

    // The whole window takes dropped files and folders.
    let drop = Bersaglio::new(mtm, |files| INBOX.with_borrow_mut(|i| i.extend(files)));
    let m = MARGIN;
    rb::aggancia(&body, &drop, NSEdgeInsets { top: m, left: m, bottom: m, right: m });
    window.setContentView(Some(&drop));
    window.center();
    window.makeKeyAndOrderFront(None);

    let views = Views {
        window,
        title,
        big,
        pause,
        next,
        stop,
        graph,
        bar,
        name,
        left,
        items,
        details,
        summary,
        errors,
        count,
        queue_scroll,
        queue,
        body,
    };
    let mut ferry = Ferry {
        t,
        sched: Scheduler::default(),
        ctl: Control::new(),
        engine: None,
        paused: false,
        progress: None,
        graph: Vec::new(),
        hide_details: false,
        started: Instant::now(),
        result: None,
        adding: VecDeque::new(),
        questions: VecDeque::new(),
        asked: 0,
        show_queue: false,
        last: None,
        dropped: Vec::new(),
        folders: VecDeque::new(),
        views,
        target: target.retain(),
        queue_key: Vec::new(),
        shape: 0,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(p) = parse(&args) {
        match p.dest {
            Some(dest) => ferry.queue(p.mode, dest, p.sources),
            None => ferry.folders.push_back((p.mode, p.sources)),
        }
    }
    STATE.set(Some(ferry));
    tick(mtm);
    rb::ogni(0.1, target, sel!(tick:));
}

pub fn run() {
    let mtm = rb::principale();
    let delegate = Delegate::new(mtm);
    let lang = rb::lingua_del_mac("FERRY_LANG");
    let t = Catalog::for_locale(lang.codice());
    rb::avvia(mtm, ProtocolObject::from_ref(&*delegate), |app| {
        Barra::nuova(mtm, "Ferry", lang, None)
            .archivio(vec![
                Voce::new(format!("{}…", t.tr("Copy")), sel!(copyFiles:), "o"),
                Voce::new(format!("{}…", t.tr("Move")), sel!(moveFiles:), "m")
                    .con(objc2_app_kit::NSEventModifierFlags::Shift),
            ])
            .composizione()
            .vista(vec![
                Voce::new(t.tr("Show queue"), sel!(toggleQueue:), "l"),
                Voce::new(t.tr("More details"), sel!(toggleDetails:), "d"),
                Voce::separatore(),
                Voce::new(t.tr("Pause"), sel!(pause:), "p"),
                Voce::new(t.tr("Stop this one, go to the next"), sel!(next:), "]"),
                Voce::new(t.tr("Stop all"), sel!(stopAll:), "."),
            ])
            .finestra()
            .installa(app);
    });
}
