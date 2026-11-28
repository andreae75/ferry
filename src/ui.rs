use crate::clash::{self, Clash, Item};
use crate::engine::{self, Control, Decision, Job, Mode, Msg, Progress, Queue};
use crate::i18n::{tr, trf, trn};
use adw::prelude::*;
use gtk::glib;
use std::path::{Path, PathBuf};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One `ferry copy|move` command line.
pub struct Params {
    pub sources: Vec<PathBuf>,
    pub dest: Option<PathBuf>,
    pub mode: Mode,
}

fn human_bytes(b: f64) -> String {
    const U: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut v = b;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{} B", v as u64)
    } else {
        format!("{:.1} {}", v, U[i])
    }
}

fn human_time(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        trf("{s} s", &[("s", s.to_string())])
    } else if s < 3600 {
        trf("{m} min {s} s", &[("m", (s / 60).to_string()), ("s", (s % 60).to_string())])
    } else {
        trf("{h} h {m} min", &[("h", (s / 3600).to_string()), ("m", ((s % 3600) / 60).to_string())])
    }
}

fn button(label: &str, class: Option<&str>) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    b.add_css_class("pill");
    if let Some(c) = class {
        b.add_css_class(c);
    }
    b
}

/// Sets an icon on a button; if the current icon theme does not have it,
/// falls back to a text glyph so the button is never blank.
fn set_icon(b: &gtk::Button, icon: &str, glyph: &str) {
    let has = gtk::gdk::Display::default()
        .map(|d| gtk::IconTheme::for_display(&d).has_icon(icon))
        .unwrap_or(false);
    if has {
        b.set_icon_name(icon);
    } else {
        b.set_label(glyph);
    }
}

fn icon_button(icon: &str, glyph: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .tooltip_text(tip)
        .css_classes(["circular"])
        .build();
    set_icon(&b, icon, glyph);
    b.set_size_request(48, 48);
    b
}

fn on_right_click(widget: &gtk::Widget, open: impl Fn(&gtk::Widget, f64, f64) + 'static) {
    let click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
    click.connect_pressed(move |g, _, x, y| {
        if let Some(w) = g.widget() {
            g.set_state(gtk::EventSequenceState::Claimed);
            open(&w, x, y);
        }
    });
    widget.add_controller(click);
}

/// If `dest` already holds an item like `source`: (is a folder, its name).
/// Mismatched kinds and copies onto itself are left to the engine.
fn existing(source: &Path, dest: &Path) -> Option<(bool, String)> {
    let name = source.file_name()?;
    let target = dest.join(name);
    let folder = std::fs::symlink_metadata(source).ok()?.is_dir();
    std::fs::symlink_metadata(&target).ok()?;
    let itself = matches!(
        (std::fs::canonicalize(source), std::fs::canonicalize(&target)),
        (Ok(a), Ok(b)) if a == b
    );
    (!itself && folder == target.is_dir()).then(|| (folder, name.to_string_lossy().into_owned()))
}

/// Highlight of the selected queue row; loaded once per display.
fn load_css() {
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    if DONE.replace(true) {
        return;
    }
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let css = gtk::CssProvider::new();
    css.load_from_data(
        ".queue-row.selected { background-color: alpha(@accent_bg_color, 0.25); border-radius: 8px; }",
    );
    gtk::style_context_add_provider_for_display(
        &display,
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn on_left_click(widget: &gtk::Widget, action: impl Fn() + 'static) {
    let click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_PRIMARY).build();
    click.connect_pressed(move |_, _, _, _| action());
    widget.add_controller(click);
}

const GRAPH_SECS: f64 = 60.0;

/// Speed graph: (seconds since start, bytes/s) samples.
fn make_graph(data: Rc<RefCell<VecDeque<(f64, f64)>>>) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_height(90)
        .hexpand(true)
        .build();
    area.add_css_class("card");
    area.set_draw_func(move |a, cr, w, h| {
        let (w, h) = (w as f64, h as f64);
        let fg = a.color();
        let ac = adw::StyleManager::default().accent_color_rgba();
        // grid
        cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.12);
        cr.set_line_width(1.0);
        for i in 1..4 {
            let y = h * i as f64 / 4.0;
            cr.move_to(0.0, y);
            cr.line_to(w, y);
        }
        let _ = cr.stroke();
        let d = data.borrow();
        if d.len() < 2 {
            return;
        }
        let tmax = d.back().map(|p| p.0).unwrap_or(0.0);
        let t0 = (tmax - GRAPH_SECS).max(0.0);
        let span = GRAPH_SECS.max(tmax - t0);
        let vmax = d.iter().map(|p| p.1).fold(1.0_f64, f64::max) * 1.15;
        let pt = |t: f64, v: f64| ((t - t0) / span * w, h - 2.0 - v / vmax * (h - 6.0));
        let mut first = true;
        let mut last_x = 0.0;
        let mut first_x = 0.0;
        for &(t, v) in d.iter().filter(|p| p.0 >= t0) {
            let (x, y) = pt(t, v);
            if first {
                cr.move_to(x, y);
                first_x = x;
                first = false;
            } else {
                cr.line_to(x, y);
            }
            last_x = x;
        }
        cr.set_source_rgba(ac.red() as f64, ac.green() as f64, ac.blue() as f64, 1.0);
        cr.set_line_width(2.0);
        let _ = cr.stroke_preserve();
        cr.line_to(last_x, h);
        cr.line_to(first_x, h);
        cr.close_path();
        cr.set_source_rgba(ac.red() as f64, ac.green() as f64, ac.blue() as f64, 0.22);
        let _ = cr.fill();
    });
    area
}

/// "Apply to all" answers, shared by the operations of one selection.
#[derive(Default)]
struct Answers {
    file: Cell<Option<Decision>>,
    folder: Cell<Option<Decision>>,
}

/// A copy or move, running or waiting in the queue.
struct Task {
    mode: Mode,
    dest: PathBuf,
    /// Sources not yet picked up by the engine.
    sources: Arc<Queue>,
    /// What it touches, to warn about overlapping operations.
    paths: RefCell<Vec<Item>>,
    answers: Rc<Answers>,
    /// Answer given while queueing, for the item that already existed then:
    /// (is a folder, decision).
    preset: Cell<Option<(bool, Decision)>>,
}

impl Task {
    fn new(mode: Mode, dest: PathBuf, sources: Vec<PathBuf>, answers: Rc<Answers>) -> Rc<Self> {
        let queue = Queue::new();
        let paths = RefCell::new(clash::items(&sources, &dest));
        queue.add(sources);
        Rc::new(Self { mode, dest, sources: queue, paths, answers, preset: Cell::new(None) })
    }

    fn dest_name(&self) -> String {
        self.dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.dest.display().to_string())
    }

    fn source_paths(&self) -> Vec<PathBuf> {
        self.paths.borrow().iter().map(|i| i.src.clone()).collect()
    }

    /// What is being copied or moved.
    fn name(&self) -> String {
        self.paths
            .borrow()
            .first()
            .and_then(|i| i.src.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default()
    }

    /// Title while running.
    fn running_title(&self) -> String {
        let args = [("name", self.name()), ("dest", self.dest_name())];
        match self.mode {
            Mode::Copy => trf("Copying “{name}” to “{dest}”", &args),
            Mode::Move => trf("Moving “{name}” to “{dest}”", &args),
        }
    }

    /// Title in the list.
    fn list_title(&self) -> String {
        let args = [("name", self.name()), ("dest", self.dest_name())];
        match self.mode {
            Mode::Copy => trf("Copy “{name}” to “{dest}”", &args),
            Mode::Move => trf("Move “{name}” to “{dest}”", &args),
        }
    }
}

struct Finished {
    sources: Vec<PathBuf>,
    mode: Mode,
    dest: PathBuf,
    result: String,
    failed: bool,
}

/// The single Ferry window: runs one task at a time, the others wait.
pub struct Window {
    app: adw::Application,
    win: adw::ApplicationWindow,
    status: gtk::Label,
    current_lbl: gtk::Label,
    bar: gtk::ProgressBar,
    bytes_lbl: gtk::Label,
    speed_lbl: gtk::Label,
    eta_lbl: gtk::Label,
    files_lbl: gtk::Label,
    errors_lbl: gtk::Label,
    pause_btn: gtk::Button,
    /// Stops everything: the current operation and the queued ones.
    cancel_btn: gtk::Button,
    /// Stops only the current operation; the next one starts.
    next_btn: gtk::Button,
    close_btn: gtk::Button,
    graph: gtk::DrawingArea,
    graph_data: Rc<RefCell<VecDeque<(f64, f64)>>>,
    summary: gtk::Box,
    summary_lbl: gtk::Label,
    queue_btn: gtk::Button,
    /// Context menu of a queue row, while open.
    menu: RefCell<Option<gtk::Popover>>,
    /// The queue window, while open.
    queue_win: RefCell<Option<(adw::Window, gtk::Grid)>>,
    /// Row selected in the queue window; it follows the task when it moves.
    selected: RefCell<Option<Rc<Task>>>,
    /// Backgrounds of the selectable rows, to highlight the selected one.
    rows: RefCell<Vec<(Rc<Task>, gtk::Box)>>,

    ctl: RefCell<Arc<Control>>,
    running: RefCell<Option<Rc<Task>>>,
    pending: RefCell<VecDeque<Rc<Task>>>,
    finished: RefCell<Vec<Finished>>,
    /// Operation and destination of the last task, for drops made after the end.
    last: RefCell<Option<(Mode, PathBuf)>>,
    paused: Cell<bool>,
    last_speed: Cell<f64>,
    /// Counts the tasks run, to stop the previous graph timer.
    generation: Cell<u32>,
    closed: Cell<bool>,
}

impl Window {
    pub fn new(app: &adw::Application) -> Rc<Self> {
        let win = adw::ApplicationWindow::builder()
            .application(app)
            .default_width(520)
            .resizable(false)
            .title("Ferry")
            .build();

        let status = gtk::Label::builder()
            .label(tr("Preparing…"))
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .max_width_chars(40)
            .css_classes(["title-3"])
            .build();
        let current_lbl = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["dim-label"])
            .build();
        let bar = gtk::ProgressBar::new();
        let bytes_lbl = gtk::Label::builder().xalign(0.0).hexpand(true).build();
        let speed_lbl = gtk::Label::builder().xalign(1.0).build();
        let eta_lbl = gtk::Label::builder().xalign(0.0).css_classes(["dim-label"]).build();
        let files_lbl = gtk::Label::builder().xalign(1.0).css_classes(["dim-label"]).build();
        let errors_lbl = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .visible(false)
            .css_classes(["error"])
            .build();
        let hint = gtk::Label::builder()
            .label(tr("Drag more files here to add them"))
            .wrap(true)
            .css_classes(["dim-label", "caption"])
            .build();

        let row1 = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row1.append(&bytes_lbl);
        row1.append(&speed_lbl);
        let row2 = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        eta_lbl.set_hexpand(true);
        row2.append(&eta_lbl);
        row2.append(&files_lbl);

        let pause_btn = icon_button("media-playback-pause-symbolic", "⏸", &tr("Pause"));
        let next_btn = icon_button("media-skip-forward-symbolic", "⏭", &tr("Stop this one, go to the next"));
        let cancel_btn = icon_button("media-playback-stop-symbolic", "⏹", &tr("Stop all"));
        let graph_data: Rc<RefCell<VecDeque<(f64, f64)>>> = Rc::new(RefCell::new(VecDeque::new()));
        let graph = make_graph(graph_data.clone());

        // The graph can be collapsed, leaving only the progress bar and the stats.
        // The choice is remembered in ~/.config/ferry/graph-collapsed.
        let collapsed_file = glib::user_config_dir().join("ferry").join("graph-collapsed");
        let collapsed = collapsed_file.exists();
        let revealer = gtk::Revealer::builder()
            .child(&graph)
            .reveal_child(!collapsed)
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .build();
        let toggle = gtk::Button::builder()
            .css_classes(["flat", "circular"])
            .tooltip_text(tr("Show or hide the graph"))
            .build();
        if collapsed {
            set_icon(&toggle, "pan-down-symbolic", "▾");
        } else {
            set_icon(&toggle, "pan-up-symbolic", "▴");
        }
        bar.set_hexpand(true);
        bar.set_valign(gtk::Align::Center);
        let bar_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar_row.append(&bar);
        bar_row.append(&toggle);
        {
            let revealer = revealer.clone();
            toggle.connect_clicked(move |b| {
                let show = !revealer.reveals_child();
                revealer.set_reveal_child(show);
                if show {
                    set_icon(b, "pan-up-symbolic", "▴");
                    let _ = std::fs::remove_file(&collapsed_file);
                } else {
                    set_icon(b, "pan-down-symbolic", "▾");
                    if let Some(d) = collapsed_file.parent() {
                        let _ = std::fs::create_dir_all(d);
                    }
                    let _ = std::fs::write(&collapsed_file, "1");
                }
            });
        }
        let close_btn = button(&tr("Close"), Some("suggested-action"));
        close_btn.set_visible(false);
        let btns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        btns.set_halign(gtk::Align::Center);
        btns.set_margin_top(8);
        btns.append(&pause_btn);
        btns.append(&next_btn);
        btns.append(&cancel_btn);
        btns.append(&close_btn);

        // Short summary of the queue; the details are in their own window.
        let summary_lbl = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .max_width_chars(48)
            .css_classes(["dim-label"])
            .build();
        let queue_btn = icon_button("view-list-symbolic", "☰", &tr("Show queue"));
        let summary = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        summary.set_margin_top(6);
        summary.set_visible(false);
        summary.append(&summary_lbl);

        // Always there, next to pause and stop.
        btns.append(&queue_btn);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
        body.set_margin_top(18);
        body.set_margin_bottom(24);
        body.set_margin_start(24);
        body.set_margin_end(24);
        for w in [
            status.upcast_ref::<gtk::Widget>(),
            current_lbl.upcast_ref(),
            bar_row.upcast_ref(),
            revealer.upcast_ref(),
            row1.upcast_ref(),
            row2.upcast_ref(),
            errors_lbl.upcast_ref(),
            btns.upcast_ref(),
            summary.upcast_ref(),
            hint.upcast_ref(),
        ] {
            body.append(w);
        }

        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());
        tv.set_content(Some(&body));
        win.set_content(Some(&tv));

        let this = Rc::new(Window {
            app: app.clone(),
            win,
            status,
            current_lbl,
            bar,
            bytes_lbl,
            speed_lbl,
            eta_lbl,
            files_lbl,
            errors_lbl,
            pause_btn,
            cancel_btn,
            next_btn,
            close_btn,
            graph,
            graph_data,
            summary,
            summary_lbl,
            queue_btn,
            menu: RefCell::new(None),
            queue_win: RefCell::new(None),
            selected: RefCell::new(None),
            rows: RefCell::default(),
            ctl: RefCell::new(Control::new()),
            running: RefCell::new(None),
            pending: RefCell::default(),
            finished: RefCell::default(),
            last: RefCell::new(None),
            paused: Cell::new(false),
            last_speed: Cell::new(0.0),
            generation: Cell::new(0),
            closed: Cell::new(false),
        });
        this.connect_signals();
        this
    }

    pub fn is_closed(&self) -> bool {
        self.closed.get()
    }

    fn connect_signals(self: &Rc<Self>) {
        let this = self.clone();
        self.win.connect_close_request(move |_| {
            // Waiting tasks would be lost: ask first.
            if !this.closed.get() && !this.pending.borrow().is_empty() {
                this.confirm_close();
                return glib::Propagation::Stop;
            }
            this.closed.set(true);
            this.pending.borrow_mut().clear();
            this.ctl.borrow().cancel();
            glib::Propagation::Proceed
        });
        let this = self.clone();
        self.cancel_btn.connect_clicked(move |_| this.stop_all());
        let this = self.clone();
        self.next_btn.connect_clicked(move |_| this.stop_current());
        let this = self.clone();
        self.pause_btn.connect_clicked(move |_| {
            this.set_paused(!this.paused.get());
            this.refresh_list();
        });
        let win = self.win.clone();
        self.close_btn.connect_clicked(move |_| win.close());
        let this = self.clone();
        self.queue_btn.connect_clicked(move |_| this.show_queue());

        // Drop files on the window: same operation, the destination is asked.
        let drop_target = gtk::DropTarget::new(gtk::gdk::FileList::static_type(), gtk::gdk::DragAction::COPY);
        let this = self.clone();
        drop_target.connect_drop(move |_, value, _, _| {
            let Ok(list) = value.get::<gtk::gdk::FileList>() else {
                return false;
            };
            let sources: Vec<PathBuf> = list.files().iter().filter_map(|f| f.path()).collect();
            !sources.is_empty() && this.add_dropped(sources)
        });
        self.win.add_controller(drop_target);
    }

    /// Cancels the running operation only: the next in the queue then starts.
    fn stop_current(&self) {
        self.ctl.borrow().cancel();
        self.next_btn.set_sensitive(false);
        self.cancel_btn.set_sensitive(false);
    }

    /// Cancels the running operation and empties the queue, asking first if
    /// something is waiting.
    fn stop_all(self: &Rc<Self>) {
        if self.pending.borrow().is_empty() {
            self.stop_current();
            return;
        }
        let dlg = adw::AlertDialog::new(
            Some(&tr("Stop all operations?")),
            Some(&tr("The current operation and the queued ones are cancelled.")),
        );
        dlg.add_responses(&[("keep", &tr("Keep running")), ("stop", &tr("Stop all"))]);
        dlg.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("keep"));
        dlg.set_close_response("keep");
        let this = self.clone();
        glib::spawn_future_local(async move {
            if dlg.choose_future(Some(&this.win)).await == "stop" {
                this.pending.borrow_mut().clear();
                if this.running.borrow().is_some() {
                    this.stop_current();
                }
                this.refresh_list();
            }
        });
    }

    fn confirm_close(self: &Rc<Self>) {
        let dlg = adw::AlertDialog::new(
            Some(&tr("Stop all operations?")),
            Some(&tr("There are queued operations. Closing the window cancels them all.")),
        );
        dlg.add_responses(&[("keep", &tr("Keep running")), ("stop", &tr("Stop all"))]);
        dlg.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("keep"));
        dlg.set_close_response("keep");
        let this = self.clone();
        glib::spawn_future_local(async move {
            if dlg.choose_future(Some(&this.win)).await == "stop" {
                this.pending.borrow_mut().clear();
                this.win.close();
            }
        });
    }

    fn set_paused(&self, p: bool) {
        self.paused.set(p);
        self.ctl.borrow().set_paused(p);
        let (icon, glyph, tip) = if p {
            ("media-playback-start-symbolic", "▶", tr("Resume"))
        } else {
            ("media-playback-pause-symbolic", "⏸", tr("Pause"))
        };
        set_icon(&self.pause_btn, icon, glyph);
        self.pause_btn.set_tooltip_text(Some(&tip));
        if p {
            self.status.set_label(&tr("Paused"));
        } else if let Some(t) = self.running.borrow().as_ref() {
            self.status.set_label(&t.running_title());
        }
    }

    /// Handles a new command line: asks for the folder if needed, then queues it.
    pub fn submit(self: &Rc<Self>, p: Params) {
        self.win.present();
        let this = self.clone();
        let hold = self.app.hold();
        glib::spawn_future_local(async move {
            let _hold = hold;
            let dest = match p.dest {
                Some(d) => d,
                None => match this.choose_folder(p.mode, p.sources.first().and_then(|s| s.parent())).await {
                    Some(d) => d,
                    None => {
                        if this.running.borrow().is_none() && this.finished.borrow().is_empty() {
                            this.win.close();
                        }
                        return;
                    }
                },
            };
            this.enqueue_each(p.mode, &dest, p.sources).await;
            if this.running.borrow().is_none() && this.finished.borrow().is_empty() {
                this.win.close();
            }
        });
    }

    async fn choose_folder(&self, mode: Mode, initial: Option<&Path>) -> Option<PathBuf> {
        let dlg = gtk::FileDialog::builder()
            .title(match mode {
                Mode::Copy => tr("Copy to which folder?"),
                Mode::Move => tr("Move to which folder?"),
            })
            .modal(true)
            .build();
        if let Some(folder) = initial {
            dlg.set_initial_folder(Some(&gtk::gio::File::for_path(folder)));
        }
        dlg.select_folder_future(Some(&self.win)).await.ok()?.path()
    }

    /// If `new` overlaps a running or waiting task, explains how and asks
    /// whether to queue it anyway. True = go ahead.
    async fn confirm_overlap(&self, new: &[Item]) -> bool {
        let found = {
            let running = self.running.borrow();
            let pending = self.pending.borrow();
            running
                .iter()
                .map(|t| (t, true))
                .chain(pending.iter().map(|t| (t, false)))
                .find_map(|(t, active)| {
                    clash::find(new, &t.paths.borrow()).map(|c| (c, t.list_title(), active))
                })
        };
        let Some((clash, operation, active)) = found else {
            return true;
        };
        let (template, new_path, queued_path) = match &clash {
            Clash::SameSource(a, b) => (tr("“{a}” is already part of this operation."), a, b),
            Clash::InsideSource(a, b) => (tr("“{a}” is inside “{b}”, which this operation is already handling."), a, b),
            Clash::ContainsSource(a, b) => (tr("“{a}” contains “{b}”, which this operation is already handling."), a, b),
            Clash::SourceIsTarget(a, b) => (tr("“{a}” is still being written to “{b}” by this operation: it may be incomplete."), a, b),
            Clash::TargetIsSource(a, b) => (tr("Writing to “{a}” touches “{b}”, which this operation is reading."), a, b),
            Clash::SameTarget(a, b) => (tr("This operation is already writing “{a}”."), a, b),
        };
        let why = template
            .replace("{a}", &new_path.display().to_string())
            .replace("{b}", &queued_path.display().to_string());
        let which = if active {
            trf("Running operation: {op}", &[("op", operation)])
        } else {
            trf("Waiting operation: {op}", &[("op", operation)])
        };
        let note = tr("If you queue it anyway it runs after the others: files may already have been moved, or you may get conflicts.");
        let dlg = adw::AlertDialog::new(
            Some(&tr("This folder is already in the queue")),
            Some(&format!("{why}\n\n{which}\n\n{note}")),
        );
        dlg.add_responses(&[("no", &tr("Do not add")), ("yes", &tr("Queue anyway"))]);
        dlg.set_default_response(Some("no"));
        dlg.set_close_response("no");
        dlg.choose_future(Some(&self.win)).await == "yes"
    }

    fn add_dropped(self: &Rc<Self>, sources: Vec<PathBuf>) -> bool {
        let like = self
            .running
            .borrow()
            .as_ref()
            .map(|t| (t.mode, t.dest.clone()))
            .or_else(|| self.last.borrow().clone());
        let Some((mode, previous)) = like else {
            return false;
        };
        let this = self.clone();
        let hold = self.app.hold();
        // Returns at once, so the drag ends before the folder chooser opens.
        glib::spawn_future_local(async move {
            let _hold = hold;
            // The destination is always asked; the chooser starts from the last one.
            let Some(dest) = this.choose_folder(mode, Some(&previous)).await else {
                return;
            };
            // Every drop is an operation of its own, even to the same folder.
            this.enqueue_each(mode, &dest, sources).await;
        });
        true
    }

    /// One operation per selected item, never grouped.
    async fn enqueue_each(self: &Rc<Self>, mode: Mode, dest: &Path, sources: Vec<PathBuf>) {
        let answers = Rc::new(Answers::default());
        for source in sources {
            let one = vec![source.clone()];
            let new = clash::items(&one, dest);
            if !self.confirm_overlap(&new).await || self.closed.get() {
                continue;
            }
            // Ask about an existing item now, not when its turn comes, so the
            // queue can then run unattended.
            let mut preset = None;
            if let Some((folder, name)) = existing(&source, dest) {
                let kept = if folder { &answers.folder } else { &answers.file };
                let (d, all) = match kept.get() {
                    Some(d) => (d, true),
                    None => self.ask_conflict(name, folder).await,
                };
                if d == Decision::Cancel {
                    break;
                }
                if all {
                    kept.set(Some(d));
                }
                if d == Decision::Skip {
                    continue;
                }
                preset = Some((folder, d));
            }
            if !self.closed.get() {
                let task = Task::new(mode, dest.to_path_buf(), one, answers.clone());
                task.preset.set(preset);
                self.enqueue(task);
            }
        }
    }

    fn enqueue(self: &Rc<Self>, task: Rc<Task>) {
        self.pending.borrow_mut().push_back(task);
        if self.running.borrow().is_none() {
            self.start_next();
        }
        self.refresh_list();
    }

    /// Updates the summary in the main window and, if open, the queue window.
    fn refresh_list(self: &Rc<Self>) {
        let pending = self.pending.borrow();
        let finished = self.finished.borrow();
        let waiting = pending.len() as u32;
        let failed = finished.iter().filter(|f| f.failed).count() as u32;
        let mut lines = Vec::new();
        // The count includes the current operation (position 0 in the grid).
        let queued = waiting + u32::from(self.running.borrow().is_some());
        if queued > 0 {
            lines.push(trn(
                "{n} operation in the queue",
                "{n} operations in the queue",
                queued,
                &[("n", queued.to_string())],
            ));
        }
        if let Some(next) = pending.front() {
            lines.push(trf("Next: {op}", &[("op", next.list_title())]));
        }
        // With a single task the main area already says everything.
        if finished.len() > 1 || (!finished.is_empty() && self.running.borrow().is_some()) {
            let done = finished.len() as u32;
            lines.push(trn("{n} finished", "{n} finished", done, &[("n", done.to_string())]));
        }
        if failed > 0 && self.running.borrow().is_some() {
            lines.push(trn(
                "{n} with errors",
                "{n} with errors",
                failed,
                &[("n", failed.to_string())],
            ));
        }
        // Nothing to go on to when nothing is waiting.
        self.next_btn.set_sensitive(self.running.borrow().is_some() && waiting > 0);
        self.summary_lbl.set_label(&lines.join("\n"));
        self.summary.set_visible(!lines.is_empty());
        drop((pending, finished));
        self.fill_queue();
    }

    fn show_queue(self: &Rc<Self>) {
        if let Some((w, _)) = self.queue_win.borrow().as_ref() {
            w.present();
            return;
        }
        load_css();
        // Spacing is inside the cells, so that a highlighted row has no gaps.
        let grid = gtk::Grid::builder()
            .row_spacing(2)
            .margin_top(12)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let scroll = gtk::ScrolledWindow::builder().child(&grid).vexpand(true).build();
        let tip = gtk::Label::builder()
            .label(tr("Right-click an operation for its actions"))
            .wrap(true)
            .margin_bottom(10)
            .css_classes(["dim-label", "caption"])
            .build();
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());
        tv.add_bottom_bar(&tip);
        tv.set_content(Some(&scroll));
        let w = adw::Window::builder()
            .title(tr("Queue"))
            .default_width(1000)
            .default_height(360)
            .transient_for(&self.win)
            .destroy_with_parent(true)
            .content(&tv)
            .build();
        let this = self.clone();
        w.connect_close_request(move |_| {
            this.close_menu();
            this.queue_win.borrow_mut().take();
            this.selected.borrow_mut().take();
            this.rows.borrow_mut().clear();
            glib::Propagation::Proceed
        });
        *self.queue_win.borrow_mut() = Some((w.clone(), grid));
        self.fill_queue();
        w.present();
    }

    /// Rows: finished tasks, then the running one (position 0), then the
    /// waiting ones, which can be moved up and down.
    fn fill_queue(self: &Rc<Self>) {
        // The rows are rebuilt: a menu still open on one of them must go.
        self.close_menu();
        let Some(grid) = self.queue_win.borrow().as_ref().map(|q| q.1.clone()) else {
            return;
        };
        while let Some(child) = grid.first_child() {
            grid.remove(&child);
        }
        self.rows.borrow_mut().clear();
        // Same padding for every cell, wider at both ends of a row.
        let pad = |cell: &gtk::Widget, col: usize| {
            cell.set_margin_top(6);
            cell.set_margin_bottom(6);
            cell.set_margin_start(if col == 0 { 10 } else { 9 });
            cell.set_margin_end(if col == 4 { 10 } else { 9 });
        };
        let label = |text: &str, class: Option<&str>| {
            let l = gtk::Label::builder().label(text).xalign(0.0).build();
            if let Some(c) = class {
                l.add_css_class(c);
            }
            l
        };
        // Literal calls, so that xgettext finds the strings.
        let headers = ["#".to_string(), tr("Operation"), tr("Source"), tr("Destination"), tr("Status")];
        for (col, text) in headers.iter().enumerate() {
            let head = label(text, Some("heading"));
            pad(head.upcast_ref(), col);
            grid.attach(&head, col as i32, 0, 1, 1);
        }
        let mut row = 0;
        let mut add_row = |position: String, marker: Option<&str>, mode: Mode, sources: &[PathBuf], dest: &Path, state: &str| {
            row += 1;
            // Attached first, so that it is drawn behind the cells.
            let back = gtk::Box::builder().css_classes(["queue-row"]).build();
            grid.attach(&back, 0, row, 5, 1);
            // A different icon (and colour) tells copies from moves at a glance.
            let (operation, icon, class) = match mode {
                Mode::Copy => (tr("Copy"), "edit-copy-symbolic", "accent"),
                Mode::Move => (tr("Move"), "edit-cut-symbolic", "warning"),
            };
            let kind = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let image = gtk::Image::from_icon_name(icon);
            image.add_css_class(class);
            kind.append(&image);
            kind.append(&label(&operation, None));
            let path = dest.display().to_string();
            let dest_lbl = label(&path, None);
            dest_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            dest_lbl.set_hexpand(true);
            dest_lbl.set_tooltip_text(Some(&path));
            let from = sources.first().map(|p| p.display().to_string()).unwrap_or_default();
            let src_lbl = label(&from, None);
            src_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            src_lbl.set_hexpand(true);
            src_lbl.set_tooltip_text(Some(&from));
            let state_lbl = label(state.lines().next().unwrap_or_default(), None);
            state_lbl.set_tooltip_text(Some(state));
            let place = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            place.append(&label(&position, Some("numeric")));
            if let Some(marker) = marker {
                let image = gtk::Image::from_icon_name(marker);
                // The current one stands out, waiting ones are quiet.
                image.add_css_class(if position == "0" { "accent" } else { "dim-label" });
                place.append(&image);
            }
            grid.attach(&place, 0, row, 1, 1);
            grid.attach(&kind, 1, row, 1, 1);
            grid.attach(&src_lbl, 2, row, 1, 1);
            grid.attach(&dest_lbl, 3, row, 1, 1);
            grid.attach(&state_lbl, 4, row, 1, 1);
            if state.contains('\n') {
                state_lbl.add_css_class("error");
            }
            let cells: [gtk::Widget; 5] = [
                place.upcast(),
                kind.upcast(),
                src_lbl.upcast(),
                dest_lbl.upcast(),
                state_lbl.upcast(),
            ];
            for (col, cell) in cells.iter().enumerate() {
                pad(cell, col);
            }
            (back, cells)
        };

        for f in self.finished.borrow().iter() {
            add_row("✓".into(), None, f.mode, &f.sources, &f.dest, &f.result);
        }
        // Position 0 is the current operation, marked like a player.
        if let Some(t) = self.running.borrow().as_ref() {
            let (state, icon) = if self.paused.get() {
                (tr("Paused"), "media-playback-pause-symbolic")
            } else {
                (tr("Running"), "media-playback-start-symbolic")
            };
            let (back, cells) =
                add_row("0".into(), Some(icon), t.mode, &t.source_paths(), &t.dest, &state);
            self.selectable(t, &back, &cells);
            // Right click on the current one: pause / resume or stop.
            for cell in cells.into_iter().chain([back.upcast()]) {
                let (this, t) = (self.clone(), t.clone());
                on_right_click(&cell, move |at, x, y| {
                    this.select(&t);
                    this.open_current_menu(at, x, y);
                });
            }
        }
        let pending = self.pending.borrow();
        for (i, t) in pending.iter().enumerate() {
            let (back, cells) = add_row(
                (i + 1).to_string(),
                Some("media-playback-pause-symbolic"),
                t.mode,
                &t.source_paths(),
                &t.dest,
                &tr("Waiting"),
            );
            let (first, last) = (i == 0, i + 1 == pending.len());
            self.selectable(t, &back, &cells);
            // Right click anywhere on a waiting row.
            for cell in cells.into_iter().chain([back.upcast()]) {
                let (this, t) = (self.clone(), t.clone());
                on_right_click(&cell, move |at, x, y| {
                    this.select(&t);
                    this.open_menu(at, x, y, &t, first, last);
                });
            }
        }
    }

    /// Makes a row selectable with a click, keeping an earlier selection.
    fn selectable(self: &Rc<Self>, task: &Rc<Task>, back: &gtk::Box, cells: &[gtk::Widget]) {
        for cell in cells.iter().chain([back.upcast_ref()]) {
            let (this, task) = (self.clone(), task.clone());
            on_left_click(cell, move || this.select(&task));
        }
        if self.selected.borrow().as_ref().is_some_and(|s| Rc::ptr_eq(s, task)) {
            back.add_css_class("selected");
        }
        self.rows.borrow_mut().push((task.clone(), back.clone()));
    }

    fn select(&self, task: &Rc<Task>) {
        *self.selected.borrow_mut() = Some(task.clone());
        for (t, back) in self.rows.borrow().iter() {
            if Rc::ptr_eq(t, task) {
                back.add_css_class("selected");
            } else {
                back.remove_css_class("selected");
            }
        }
    }

    fn open_current_menu(self: &Rc<Self>, at: &gtk::Widget, x: f64, y: f64) {
        let pause = if self.paused.get() { tr("Resume") } else { tr("Pause") };
        let (a, b, c) = (self.clone(), self.clone(), self.clone());
        let waiting = !self.pending.borrow().is_empty();
        self.popup_menu(at, x, y, vec![
            (pause, true, Box::new(move || {
                a.set_paused(!a.paused.get());
                a.refresh_list();
            })),
            (tr("Stop this one, go to the next"), waiting, Box::new(move || b.stop_current())),
            (tr("Stop all"), true, Box::new(move || c.stop_all())),
        ]);
    }

    fn open_menu(self: &Rc<Self>, at: &gtk::Widget, x: f64, y: f64, task: &Rc<Task>, first: bool, last: bool) {
        let (a, b, c) = (self.clone(), self.clone(), self.clone());
        let (ta, tb, tc) = (task.clone(), task.clone(), task.clone());
        self.popup_menu(at, x, y, vec![
            (tr("Move up"), !first, Box::new(move || a.move_task(&ta, -1))),
            (tr("Move down"), !last, Box::new(move || b.move_task(&tb, 1))),
            (tr("Remove from queue"), true, Box::new(move || {
                c.pending.borrow_mut().retain(|x| !Rc::ptr_eq(x, &tc));
                c.refresh_list();
            })),
        ]);
    }

    /// Context menu at (x, y) of `at`: (label, enabled, action).
    fn popup_menu(&self, at: &gtk::Widget, x: f64, y: f64, items: Vec<(String, bool, Box<dyn Fn()>)>) {
        self.close_menu();
        let menu = gtk::Popover::builder().has_arrow(false).halign(gtk::Align::Start).build();
        menu.add_css_class("menu");
        let entries = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for (text, enabled, action) in items {
            let b = gtk::Button::builder()
                .child(&gtk::Label::builder().label(text).xalign(0.0).build())
                .css_classes(["flat"])
                .sensitive(enabled)
                .build();
            let action: Rc<dyn Fn()> = Rc::from(action);
            b.connect_clicked(move |_| {
                let action = action.clone();
                // After the click has been handled: the menu goes away with the rows.
                glib::idle_add_local_once(move || action());
            });
            entries.append(&b);
        }
        menu.set_child(Some(&entries));
        menu.set_parent(at);
        menu.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        menu.popup();
        *self.menu.borrow_mut() = Some(menu);
    }

    fn close_menu(&self) {
        let menu = self.menu.borrow_mut().take();
        if let Some(menu) = menu {
            menu.popdown();
            menu.unparent();
        }
    }

    /// Moves a waiting task one place up (-1) or down (1).
    fn move_task(self: &Rc<Self>, task: &Rc<Task>, delta: isize) {
        {
            let mut pending = self.pending.borrow_mut();
            let Some(i) = pending.iter().position(|x| Rc::ptr_eq(x, task)) else {
                return;
            };
            let Some(j) = i.checked_add_signed(delta).filter(|&j| j < pending.len()) else {
                return;
            };
            pending.swap(i, j);
        }
        self.refresh_list();
    }

    fn start_next(self: &Rc<Self>) {
        let Some(task) = self.pending.borrow_mut().pop_front() else {
            return;
        };
        *self.running.borrow_mut() = Some(task.clone());
        *self.last.borrow_mut() = Some((task.mode, task.dest.clone()));
        *self.ctl.borrow_mut() = Control::new();
        let id = self.generation.get() + 1;
        self.generation.set(id);

        self.set_paused(false);
        self.last_speed.set(0.0);
        self.graph_data.borrow_mut().clear();
        self.bar.set_fraction(0.0);
        for l in [&self.current_lbl, &self.bytes_lbl, &self.speed_lbl, &self.eta_lbl, &self.files_lbl] {
            l.set_label("");
        }
        self.errors_lbl.set_visible(false);
        self.close_btn.set_visible(false);
        self.pause_btn.set_visible(true);
        self.cancel_btn.set_visible(true);
        self.cancel_btn.set_sensitive(true);
        self.next_btn.set_visible(true);

        // Sample the speed twice a second so pauses show up as a flat line.
        let this = self.clone();
        let t0 = Instant::now();
        glib::timeout_add_local(Duration::from_millis(500), move || {
            if this.generation.get() != id || this.running.borrow().is_none() {
                return glib::ControlFlow::Break;
            }
            let v = if this.paused.get() { 0.0 } else { this.last_speed.get() };
            {
                let mut d = this.graph_data.borrow_mut();
                d.push_back((t0.elapsed().as_secs_f64(), v));
                while d.len() > 400 {
                    d.pop_front();
                }
            }
            this.graph.queue_draw();
            glib::ControlFlow::Continue
        });

        let (tx, rx) = async_channel::unbounded::<Msg>();
        let job = Job {
            queue: task.sources.clone(),
            dest: task.dest.clone(),
            mode: task.mode,
            copy_label: tr("copy"),
            msg_inside: tr("the destination is inside the source folder"),
            msg_is_dir: tr("a folder with this name already exists"),
            msg_changed: tr("the file changed while it was being copied: the original was kept"),
        };
        let ctl = self.ctl.borrow().clone();
        std::thread::spawn(move || engine::run(job, ctl, tx));

        let this = self.clone();
        let answers = task.answers.clone();
        let task_preset = task.clone();
        // Keeps the process alive until partial files have been cleaned up.
        let hold = self.app.hold();
        glib::spawn_future_local(async move {
            let _hold = hold;
            while let Ok(msg) = rx.recv().await {
                match msg {
                    Msg::Scanning => {}
                    Msg::Progress(pr) => this.show_progress(pr),
                    Msg::Conflict { name, folder, reply } => {
                        if !this.closed.get() {
                            let kept = if folder { &answers.folder } else { &answers.file };
                            // The first conflict of that kind is the item asked about
                            // while queueing.
                            let preset = task_preset.preset.get().filter(|p| p.0 == folder);
                            let answer = if let Some((_, d)) = preset {
                                task_preset.preset.set(None);
                                (d, false)
                            } else {
                                match kept.get() {
                                    Some(d) => (d, true),
                                    None => this.ask_conflict(name, folder).await,
                                }
                            };
                            if preset.is_none() && answer.1 && answer.0 != Decision::Cancel {
                                kept.set(Some(answer.0));
                            }
                            let _ = reply.send(answer);
                        }
                    }
                    Msg::Finished { errors, cancelled, bytes, files, elapsed } => {
                        this.finish(errors, cancelled, bytes, files, elapsed);
                        break;
                    }
                }
            }
        });
    }

    fn show_progress(&self, pr: Progress) {
        let frac = if pr.total > 0 { pr.done as f64 / pr.total as f64 } else { 0.0 };
        self.bar.set_fraction(frac.min(1.0));
        self.current_lbl.set_label(&pr.current);
        self.bytes_lbl.set_label(&trf(
            "{a} of {b}",
            &[("a", human_bytes(pr.done as f64)), ("b", human_bytes(pr.total as f64))],
        ));
        self.files_lbl.set_label(&trf(
            "{a} of {b} files",
            &[("a", pr.files_done.to_string()), ("b", pr.files_total.to_string())],
        ));
        if !self.paused.get() {
            self.last_speed.set(pr.speed);
            if pr.speed > 0.0 {
                self.speed_lbl.set_label(&format!("{}/s", human_bytes(pr.speed)));
            } else {
                self.speed_lbl.set_label("");
            }
            // From the average: the current speed jumps too much to predict.
            if pr.average > 0.0 {
                let left = pr.total.saturating_sub(pr.done) as f64 / pr.average;
                self.eta_lbl.set_label(&trf(
                    "Estimated: {t} remaining",
                    &[("t", human_time(Duration::from_secs_f64(left)))],
                ));
            } else {
                self.eta_lbl.set_label("");
            }
        }
    }

    async fn ask_conflict(&self, name: String, folder: bool) -> (Decision, bool) {
        let (title, body) = if folder {
            (
                tr("Folder already exists"),
                tr("A folder named “{name}” already exists in the destination. Merging adds the contents to it and asks before replacing any file."),
            )
        } else {
            (
                tr("File already exists"),
                tr("“{name}” already exists in the destination folder. What do you want to do?"),
            )
        };
        let dlg = adw::AlertDialog::new(Some(&title), Some(&body.replace("{name}", &name)));
        dlg.add_responses(&[("cancel", &tr("Cancel")), ("skip", &tr("Skip")), ("both", &tr("Keep both"))]);
        if folder {
            dlg.add_response("merge", &tr("Merge"));
            dlg.set_response_appearance("merge", adw::ResponseAppearance::Suggested);
            dlg.set_default_response(Some("merge"));
        } else {
            dlg.add_response("replace", &tr("Replace"));
            dlg.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
            dlg.set_default_response(Some("both"));
        }
        dlg.set_close_response("cancel");
        let all = gtk::CheckButton::with_label(&tr("Apply to all"));
        dlg.set_extra_child(Some(&all));
        let d = match dlg.choose_future(Some(&self.win)).await.as_str() {
            "skip" => Decision::Skip,
            "both" => Decision::KeepBoth,
            "replace" => Decision::Replace,
            "merge" => Decision::Merge,
            _ => Decision::Cancel,
        };
        (d, all.is_active())
    }

    fn finish(
        self: &Rc<Self>,
        errors: Vec<String>,
        cancelled: bool,
        bytes: u64,
        files: usize,
        elapsed: Duration,
    ) {
        let Some(task) = self.running.borrow_mut().take() else {
            return;
        };
        let nerr = errors.len() as u32;
        let result = if cancelled {
            tr("Cancelled")
        } else if nerr == 0 {
            tr("Completed")
        } else {
            trn(
                "Completed with {n} error",
                "Completed with {n} errors",
                nerr,
                &[("n", nerr.to_string())],
            )
        };
        let mut detail = errors.iter().take(6).cloned().collect::<Vec<_>>().join("\n");
        if errors.len() > 6 {
            detail.push_str("\n…");
        }
        self.finished.borrow_mut().push(Finished {
            sources: task.source_paths(),
            mode: task.mode,
            dest: task.dest.clone(),
            result: if detail.is_empty() { result.clone() } else { format!("{result}\n{detail}") },
            failed: nerr > 0,
        });

        if !self.pending.borrow().is_empty() {
            self.start_next();
            self.refresh_list();
            return;
        }

        // Close the graph with a final point at the last known speed.
        {
            let mut d = self.graph_data.borrow_mut();
            if let Some(&(t, v)) = d.back() {
                d.push_back((t + 0.2, v));
            }
        }
        self.graph.queue_draw();
        self.pause_btn.set_visible(false);
        self.cancel_btn.set_visible(false);
        self.next_btn.set_visible(false);
        self.close_btn.set_visible(true);
        self.close_btn.grab_focus();
        self.speed_lbl.set_label("");
        self.eta_lbl.set_label("");
        self.current_lbl.set_label("");
        self.files_lbl.set_label("");
        if !cancelled {
            self.bar.set_fraction(1.0);
        }
        self.status.set_label(&result);
        self.bytes_lbl.set_label(&trf(
            "{files} files, {size} in {time} (average {speed}/s)",
            &[
                ("files", files.to_string()),
                ("size", human_bytes(bytes as f64)),
                ("time", human_time(elapsed)),
                ("speed", human_bytes(bytes as f64 / elapsed.as_secs_f64().max(0.001))),
            ],
        ));
        if !detail.is_empty() {
            self.errors_lbl.set_label(&detail);
            self.errors_lbl.set_visible(true);
        }
        self.refresh_list();
    }
}
