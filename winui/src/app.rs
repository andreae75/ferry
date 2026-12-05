//! The window. All the decisions live in `ferry_core`; this shows them.
use ferry_core::clash::Clash;
use ferry_core::engine::{self, Control, Decision, Mode, Msg, Progress};
use ferry_core::model::{Adding, Scheduler, Step, human_bytes, human_time};
use ferry_core::po::Catalog;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_reactor::*;

const WIDTH: f64 = 520.0;
const GRAPH_W: f64 = WIDTH - 48.0;
const GRAPH_H: f64 = 80.0;
/// Speed samples kept for the graph, one every `SAMPLE`.
const SAMPLES: usize = 120;
const SAMPLE: Duration = Duration::from_millis(500);

/// The running engine, so that closing the window can still stop it cleanly.
static ENGINE: Mutex<Option<(Arc<Control>, JoinHandle<()>)>> = Mutex::new(None);

/// One `ferry copy|move [--to FOLDER] FILE...` command line.
#[derive(Clone, PartialEq)]
pub struct Params {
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

pub fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = App::run_component::<Ferry>(parse(&args)) {
        // There is no console: leave a trace where it can be read.
        let _ = std::fs::write(std::env::temp_dir().join("ferry-error.txt"), format!("{e:?}"));
    }
    // The window is gone: stop the copy and let it remove partial files.
    if let Some((ctl, thread)) = ENGINE.lock().unwrap().take() {
        ctl.cancel();
        let give_up = Instant::now() + Duration::from_secs(10);
        while !thread.is_finished() && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// An engine message, taken once by the window.
type Event = Arc<Mutex<Option<Msg>>>;

#[derive(Clone)]
pub enum Message {
    /// The window exists by now: give it its icon.
    WindowReady,
    Engine(Event, async_channel::Receiver<Msg>),
    Folder(Mode, Vec<PathBuf>, Option<PathBuf>),
    Dropped(Vec<PathBuf>),
    Answer(u64, Choice),
    ApplyAll(bool),
    Pause,
    Next,
    StopAll,
    ToggleQueue,
    Select(u64),
    Menu(u64, String),
    CurrentMenu(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Choice {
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

struct Ferry {
    t: Catalog,
    sched: Scheduler,
    ctl: Arc<Control>,
    paused: bool,
    progress: Option<Progress>,
    graph: VecDeque<f64>,
    sampled: Instant,
    started: Instant,
    /// Title and details of the last operation that ended.
    result: Option<(String, String, String)>,
    adding: VecDeque<Adding>,
    questions: VecDeque<(u64, Question)>,
    asked: u64,
    apply_all: bool,
    show_queue: bool,
    selected: Option<u64>,
    last: Option<(Mode, PathBuf)>,
}

impl Component for Ferry {
    type Input = Option<Params>;
    type Message = Message;

    fn create(input: &Self::Input, ctx: &ComponentContext<Self>) -> Self {
        let locale = sys_locale::get_locale().unwrap_or_default();
        let mut app = Ferry {
            t: Catalog::for_locale(&locale),
            sched: Scheduler::default(),
            ctl: Control::new(),
            paused: false,
            progress: None,
            graph: VecDeque::new(),
            sampled: Instant::now(),
            started: Instant::now(),
            result: None,
            adding: VecDeque::new(),
            questions: VecDeque::new(),
            asked: 0,
            apply_all: false,
            show_queue: false,
            selected: None,
            last: None,
        };
        ctx.spawn_background(|_| {
            std::thread::sleep(Duration::from_millis(250));
            Message::WindowReady
        });
        if let Some(p) = input.clone() {
            match p.dest {
                Some(d) => {
                    app.queue(p.mode, d, p.sources);
                    app.advance(ctx);
                }
                None => app.choose_folder(ctx, p.mode, p.sources),
            }
        }
        app
    }

    fn update(&mut self, message: Message, ctx: &ComponentContext<Self>) {
        match message {
            Message::WindowReady => crate::icon::apply(),
            Message::Engine(event, rx) => {
                match event.lock().unwrap().take() {
                    Some(msg) => {
                        if !self.engine(msg) {
                            listen(ctx, rx);
                        }
                    }
                    // The engine ended without saying so: do not stay stuck.
                    None => self.finished(
                        vec!["the copy engine stopped unexpectedly".into()],
                        false,
                        0,
                        0,
                        Duration::ZERO,
                    ),
                }
            }
            Message::Folder(mode, sources, dest) => {
                if let Some(dest) = dest {
                    self.queue(mode, dest, sources);
                }
            }
            Message::Dropped(sources) if sources.is_empty() => {}
            Message::Dropped(sources) => match self.like() {
                Some(mode) => self.choose_folder(ctx, mode, sources),
                None => self.ask(Question::DropMode(sources)),
            },
            Message::Answer(id, choice) => self.answer(ctx, id, choice),
            Message::ApplyAll(v) => self.apply_all = v,
            Message::Pause => self.set_paused(!self.paused),
            Message::Next => self.ctl.cancel(),
            Message::StopAll => self.stop_all(),
            Message::ToggleQueue => self.show_queue = !self.show_queue,
            Message::Select(id) => self.selected = Some(id),
            Message::Menu(id, label) => {
                self.selected = Some(id);
                if label == self.t.tr("Move up") {
                    self.sched.move_task(id, -1);
                } else if label == self.t.tr("Move down") {
                    self.sched.move_task(id, 1);
                } else if label == self.t.tr("Remove from queue") {
                    self.sched.remove(id);
                }
            }
            Message::CurrentMenu(label) => {
                if label == self.t.tr("Pause") || label == self.t.tr("Resume") {
                    self.set_paused(!self.paused);
                } else if label == self.t.tr("Stop all") {
                    self.stop_all();
                } else {
                    self.ctl.cancel();
                }
            }
        }
        self.advance(ctx);
    }

    fn view(&self, _input: &Self::Input, ctx: &mut ViewContext<Self>) -> View {
        ctx.window_title("Ferry");
        ctx.window_visuals(WindowVisuals::new().client_size(WIDTH, 600.0));

        let mut parts: Vec<KeyedView> = Vec::new();
        let mut add = |key: &str, view: View| parts.push(KeyedView::new(key.to_string(), view));
        let t = &self.t;
        let running = self.sched.running.as_ref();

        let title = match (running, &self.result) {
            (Some(_), _) if self.paused => t.tr("Paused"),
            (Some(task), _) => task.running_title(t),
            (None, Some(r)) => r.0.clone(),
            (None, None) => "Ferry".to_string(),
        };
        add("title", wrapped(title, 20.0));

        if let Some(p) = &self.progress {
            add("current", wrapped(p.current.clone(), 13.0));
            let frac = if p.total > 0 { p.done as f64 / p.total as f64 } else { 0.0 };
            add(
                "bar",
                ProgressBar::new().maximum(1.0).value(frac.min(1.0)).show_paused(self.paused).into(),
            );
            add("graph", self.graph_view());
            let bytes = t.trf(
                "{a} of {b}",
                &[("a", human_bytes(p.done as f64)), ("b", human_bytes(p.total as f64))],
            );
            let speed = if p.speed > 0.0 && !self.paused {
                format!("{}/s", human_bytes(p.speed))
            } else {
                String::new()
            };
            add("bytes", two_columns(bytes, speed));
            let left = if p.average > 0.0 && !self.paused {
                let secs = p.total.saturating_sub(p.done) as f64 / p.average;
                let time = human_time(Duration::from_secs_f64(secs), t);
                t.trf("Estimated: {t} remaining", &[("t", time)])
            } else {
                String::new()
            };
            let files = t.trf(
                "{a} of {b} files",
                &[("a", p.files_done.to_string()), ("b", p.files_total.to_string())],
            );
            add("eta", two_columns(left, files));
        } else if let Some((_, summary, errors)) = &self.result {
            add("summary", wrapped(summary.clone(), 14.0));
            if !errors.is_empty() {
                add(
                    "errors",
                    TextBlock::new()
                        .text(errors.clone())
                        .text_wrapping(Some(TextWrapping::Wrap))
                        .is_text_selection_enabled(Some(true))
                        .foreground(Brush::Theme(ThemeBrush::SystemCritical))
                        .into(),
                );
            }
        }

        let busy = running.is_some();
        let (pause_icon, pause_tip) = if self.paused {
            (Symbol::Play, t.tr("Resume"))
        } else {
            (Symbol::Pause, t.tr("Pause"))
        };
        let buttons = StackPanel::new()
            .orientation(Some(Orientation::Horizontal))
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .children((
                icon_button(pause_icon, pause_tip, busy, ctx.message(Message::Pause)),
                icon_button(
                    Symbol::Next,
                    t.tr("Stop this one, go to the next"),
                    busy && !self.sched.pending.is_empty(),
                    ctx.message(Message::Next),
                ),
                icon_button(Symbol::Stop, t.tr("Stop all"), busy, ctx.message(Message::StopAll)),
                icon_button(Symbol::List, t.tr("Show queue"), true, ctx.message(Message::ToggleQueue)),
            ));
        add("buttons", buttons);

        let queued = self.sched.pending.len() as u32 + u32::from(busy);
        if queued > 0 {
            let mut line = t.trn(
                "{n} operation in the queue",
                "{n} operations in the queue",
                queued,
                &[("n", queued.to_string())],
            );
            if let Some(next) = self.sched.pending.front() {
                line.push('\n');
                line.push_str(&t.trf("Next: {op}", &[("op", next.list_title(t))]));
            }
            add("count", wrapped(line, 13.0));
        }
        if self.show_queue {
            add("queue", self.queue_view(ctx));
        }
        add("hint", wrapped(t.tr("Drag more files here to add them"), 12.0));

        if let Some((id, question)) = self.questions.front() {
            // A new key for each question, so that it opens as a new dialog.
            parts.push(KeyedView::new(format!("dialog-{id}"), self.dialog(ctx, *id, question)));
        }

        let body = StackPanel::new().spacing(10.0).margin(Thickness::uniform(24.0)).keyed_children(parts);
        let drop = ctx.callback(|data: DroppedData| match data {
            DroppedData::StorageItems(items) => Message::Dropped(
                items.into_iter().filter(|i| !i.path.is_empty()).map(|i| PathBuf::from(i.path)).collect(),
            ),
            _ => Message::Dropped(Vec::new()),
        });
        Border::new()
            .background(Brush::Theme(ThemeBrush::SolidBackground))
            .drop_policy(DragDropPolicy::new().storage_items(DragDropAction::new(DragDropOperation::Copy)))
            .on_drop(drop)
            .content(ScrollViewer::new().content(body))
    }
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

    /// Cancels everything, asking first if something is waiting.
    fn stop_all(&mut self) {
        if self.sched.pending.is_empty() {
            self.ctl.cancel();
        } else {
            self.ask(Question::StopAll);
        }
    }

    fn ask(&mut self, question: Question) {
        self.asked += 1;
        self.questions.push_back((self.asked, question));
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.ctl.set_paused(paused);
    }

    /// The folder chooser needs its own thread: it blocks and has its own loop.
    fn choose_folder(&self, ctx: &ComponentContext<Self>, mode: Mode, sources: Vec<PathBuf>) {
        if sources.is_empty() {
            return;
        }
        let title = self.t.tr(match mode {
            Mode::Copy => "Copy to which folder?",
            Mode::Move => "Move to which folder?",
        });
        let start = self
            .last
            .as_ref()
            .map(|l| l.1.clone())
            .or_else(|| sources[0].parent().map(Path::to_path_buf));
        ctx.spawn_background(move |_| {
            let chosen = std::thread::spawn(move || {
                let mut dialog = rfd::FileDialog::new().set_title(title);
                if let Some(dir) = start {
                    dialog = dialog.set_directory(dir);
                }
                dialog.pick_folder()
            })
            .join()
            .ok()
            .flatten();
            Message::Folder(mode, sources, chosen)
        });
    }

    /// Queues what can be queued and starts the next operation.
    fn advance(&mut self, ctx: &ComponentContext<Self>) {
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
        *ENGINE.lock().unwrap() = Some((self.ctl.clone(), thread));
        listen(ctx, rx);
    }

    /// Handles a message of the running operation; true when it ended.
    fn engine(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Scanning => {}
            Msg::Progress(p) => {
                if !self.paused && self.sampled.elapsed() >= SAMPLE {
                    self.sampled = Instant::now();
                    self.graph.push_back(p.speed);
                    while self.graph.len() > SAMPLES {
                        self.graph.pop_front();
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
                    self.questions
                        .push_front((self.asked, Question::Running { name, folder, reply }));
                }
            },
            Msg::Finished { errors, cancelled, bytes, files, elapsed } => {
                self.finished(errors, cancelled, bytes, files, elapsed);
                return true;
            }
        }
        false
    }

    fn finished(
        &mut self,
        errors: Vec<String>,
        cancelled: bool,
        bytes: u64,
        files: usize,
        elapsed: Duration,
    ) {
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
        if let Some((_, thread)) = ENGINE.lock().unwrap().take() {
            let _ = thread.join();
        }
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

    fn answer(&mut self, ctx: &ComponentContext<Self>, id: u64, choice: Choice) {
        // A late event of a dialog already answered is ignored.
        let Some(i) = self.questions.iter().position(|q| q.0 == id) else {
            return;
        };
        let Some((_, question)) = self.questions.remove(i) else {
            return;
        };
        let all = std::mem::take(&mut self.apply_all);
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
                Choice::Primary => self.choose_folder(ctx, Mode::Copy, sources),
                Choice::Secondary => self.choose_folder(ctx, Mode::Move, sources),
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

    fn dialog(&self, ctx: &mut ViewContext<Self>, id: u64, question: &Question) -> View {
        let t = &self.t;
        let closed = ctx.callback(move |r: ContentDialogResult| {
            let choice = match r {
                ContentDialogResult::Primary => Choice::Primary,
                ContentDialogResult::Secondary => Choice::Secondary,
                _ => Choice::Close,
            };
            Message::Answer(id, choice)
        });
        let dialog = ContentDialog::new().is_open(true).on_closed(closed);
        match question {
            Question::Overlap(text) => dialog
                .title(t.tr("This folder is already in the queue"))
                .primary_button_text(t.tr("Queue anyway"))
                .close_button_text(t.tr("Do not add"))
                .content(wrapped(text.clone(), 14.0)),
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
                let content = StackPanel::new().spacing(10.0).children((
                    wrapped(t.trf(body, &[("name", name.clone())]), 14.0),
                    CheckBox::new()
                        .is_checked(self.apply_all)
                        .on_is_checked_changed(ctx.callback(Message::ApplyAll))
                        .content(t.tr("Apply to all")),
                    Button::new()
                        .on_click(ctx.message(Message::Answer(id, Choice::Skip)))
                        .content(t.tr("Skip")),
                ));
                dialog
                    .title(t.tr(title))
                    .primary_button_text(t.tr(primary))
                    .secondary_button_text(t.tr("Keep both"))
                    .close_button_text(t.tr("Cancel"))
                    .content(content)
            }
            Question::DropMode(sources) => dialog
                .title("Ferry")
                .primary_button_text(t.tr("Copy"))
                .secondary_button_text(t.tr("Move"))
                .close_button_text(t.tr("Cancel"))
                .content(wrapped(
                    sources.iter().map(|s| s.display().to_string()).collect::<Vec<_>>().join("\n"),
                    14.0,
                )),
            Question::StopAll => dialog
                .title(t.tr("Stop all operations?"))
                .primary_button_text(t.tr("Stop all"))
                .close_button_text(t.tr("Keep running"))
                .content(wrapped(t.tr("The current operation and the queued ones are cancelled."), 14.0)),
        }
    }

    fn graph_view(&self) -> View {
        let max = self.graph.iter().copied().fold(1.0_f64, f64::max) * 1.15;
        let step = GRAPH_W / (SAMPLES - 1) as f64;
        let points: Vec<(f64, f64)> = self
            .graph
            .iter()
            .enumerate()
            .map(|(i, v)| (i as f64 * step, GRAPH_H - 2.0 - v / max * (GRAPH_H - 6.0)))
            .collect();
        let lines: Vec<KeyedView> = points
            .windows(2)
            .enumerate()
            .map(|(i, w)| {
                let line: View = Line::new()
                    .x1(w[0].0)
                    .y1(w[0].1)
                    .x2(w[1].0)
                    .y2(w[1].1)
                    .stroke(Brush::Theme(ThemeBrush::Accent))
                    .stroke_thickness(2.0)
                    .into();
                KeyedView::new(i as u64, line)
            })
            .collect();
        Border::new()
            .background(Brush::Theme(ThemeBrush::CardBackground))
            .corner_radius(CornerRadius::uniform(8.0))
            .content(Canvas::new().width(GRAPH_W).height(GRAPH_H).keyed_children(lines))
    }

    /// Position 0 is the current operation, then the waiting ones; finished
    /// ones come first, as in the GTK version.
    fn queue_view(&self, ctx: &mut ViewContext<Self>) -> View {
        let t = &self.t;
        let operation = |mode: Mode| t.tr(if mode == Mode::Copy { "Copy" } else { "Move" });
        let mut rows: Vec<KeyedView> = Vec::new();
        for (i, f) in self.sched.finished.iter().enumerate() {
            let state = if f.cancelled {
                t.tr("Cancelled")
            } else if f.errors.is_empty() {
                t.tr("Completed")
            } else {
                f.errors[0].clone()
            };
            let text = format!("{}\n→ {}\n{state}", f.source.display(), f.dest.display());
            let row = row_view("✓", operation(f.mode), text, false);
            rows.push(KeyedView::new(format!("done-{i}"), Border::new().padding(Thickness::uniform(6.0)).content(row)));
        }
        if let Some(task) = &self.sched.running {
            let state = t.tr(if self.paused { "Paused" } else { "Running" });
            let text = format!("{}\n→ {}\n{state}", task.source.display(), task.dest.display());
            let row = row_view("0", operation(task.mode), text, true);
            let pause = t.tr(if self.paused { "Resume" } else { "Pause" });
            let menu = Menu::new(
                [
                    MenuItem::item("pause", pause),
                    if self.sched.pending.is_empty() {
                        MenuItem::disabled("next", t.tr("Stop this one, go to the next"))
                    } else {
                        MenuItem::item("next", t.tr("Stop this one, go to the next"))
                    },
                    MenuItem::item("all", t.tr("Stop all")),
                ],
                ctx.callback(Message::CurrentMenu),
            );
            rows.push(KeyedView::new(task.id, with_menu(self.selectable(ctx, task.id, row), menu)));
        }
        let count = self.sched.pending.len();
        for (i, task) in self.sched.pending.iter().enumerate() {
            let text = format!(
                "{}\n→ {}\n{}",
                task.source.display(),
                task.dest.display(),
                t.tr("Waiting")
            );
            let row = row_view(&(i + 1).to_string(), operation(task.mode), text, false);
            let item = |key: &str, label: String, enabled: bool| {
                if enabled {
                    MenuItem::item(key, label)
                } else {
                    MenuItem::disabled(key, label)
                }
            };
            let id = task.id;
            let menu = Menu::new(
                [
                    item("up", t.tr("Move up"), i > 0),
                    item("down", t.tr("Move down"), i + 1 < count),
                    item("remove", t.tr("Remove from queue"), true),
                ],
                ctx.callback(move |label| Message::Menu(id, label)),
            );
            rows.push(KeyedView::new(id, with_menu(self.selectable(ctx, id, row), menu)));
        }
        StackPanel::new().spacing(2.0).keyed_children(rows)
    }

    /// A row that is highlighted when clicked (with either button).
    fn selectable(&self, ctx: &mut ViewContext<Self>, id: u64, content: View) -> View {
        let background = if self.selected == Some(id) {
            Color::argb(70, 0, 120, 215)
        } else {
            Color::transparent()
        };
        Border::new()
            .background(Brush::Solid(background))
            .corner_radius(CornerRadius::uniform(6.0))
            .padding(Thickness::uniform(6.0))
            .on_pointer_pressed(ctx.callback(move |_: PointerEventInfo| Message::Select(id)))
            .content(content)
    }
}

/// Waits for the next message of the engine without blocking the window.
fn listen(ctx: &ComponentContext<Ferry>, rx: async_channel::Receiver<Msg>) {
    ctx.spawn_background(move |_| {
        let msg = rx.recv_blocking().ok();
        Message::Engine(Arc::new(Mutex::new(msg)), rx)
    });
}

fn wrapped(text: String, size: f64) -> View {
    TextBlock::new()
        .text(text)
        .font_size(Some(size))
        .text_wrapping(Some(TextWrapping::Wrap))
        .into()
}

fn two_columns(left: String, right: String) -> View {
    Grid::new().columns([GridLength::STAR, GridLength::Auto]).children((
        TextBlock::new().text(left),
        TextBlock::new().text(right).grid_column(1),
    ))
}

fn row_view(position: &str, operation: String, text: String, current: bool) -> View {
    let color = if current { ThemeBrush::Accent } else { ThemeBrush::PrimaryText };
    Grid::new()
        .columns([GridLength::Pixel(28.0), GridLength::Pixel(80.0), GridLength::STAR])
        .children((
            TextBlock::new().text(position).foreground(Brush::Theme(color)),
            TextBlock::new().text(operation).grid_column(1),
            TextBlock::new()
                .text(text)
                .font_size(Some(12.0))
                .text_wrapping(Some(TextWrapping::Wrap))
                .grid_column(2),
        ))
}

/// A row with its actions: windows-reactor only takes menus on buttons.
fn with_menu(row: View, menu: Menu) -> View {
    Grid::new().columns([GridLength::STAR, GridLength::Auto]).children((
        row,
        Button::new()
            .grid_column(1)
            .content(SymbolIcon::new().symbol(Some(Symbol::More)))
            .menu(menu),
    ))
}

fn icon_button(icon: Symbol, tip: String, enabled: bool, on_click: Callback<()>) -> View {
    Button::new()
        .on_click(on_click)
        .is_enabled(enabled)
        .content(SymbolIcon::new().symbol(Some(icon)))
        .tooltip(tip)
}
