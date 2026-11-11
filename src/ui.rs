use crate::engine::{self, Control, Decision, Job, Mode, Msg};
use crate::i18n::{tr, trf, trn};
use adw::prelude::*;
use gtk::glib;
use std::path::PathBuf;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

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

pub fn build(app: &adw::Application, p: Params) {
    let hold = app.hold();
    let mode = p.mode;
    let n = p.sources.len() as u32;

    let win = adw::ApplicationWindow::builder()
        .application(app)
        .default_width(520)
        .resizable(false)
        .build();
    win.set_title(Some(&match mode {
        Mode::Copy => tr("Copy"),
        Mode::Move => tr("Move"),
    }));

    let status = gtk::Label::builder()
        .label(tr("Preparing…"))
        .xalign(0.0)
        .wrap(true)
        .css_classes(["title-3"])
        .build();
    let current = gtk::Label::builder()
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

    let row1 = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row1.append(&bytes_lbl);
    row1.append(&speed_lbl);
    let row2 = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    eta_lbl.set_hexpand(true);
    row2.append(&eta_lbl);
    row2.append(&files_lbl);

    let pause_btn = icon_button("media-playback-pause-symbolic", "⏸", &tr("Pause"));
    let cancel_btn = icon_button("media-playback-stop-symbolic", "⏹", &tr("Cancel"));
    let graph_data: Rc<RefCell<VecDeque<(f64, f64)>>> = Rc::new(RefCell::new(VecDeque::new()));
    let graph = make_graph(graph_data.clone());
    let last_speed = Rc::new(Cell::new(0.0_f64));
    let running = Rc::new(Cell::new(true));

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
        let file = collapsed_file.clone();
        toggle.connect_clicked(move |b| {
            let show = !revealer.reveals_child();
            revealer.set_reveal_child(show);
            if show {
                set_icon(b, "pan-up-symbolic", "▴");
                let _ = std::fs::remove_file(&file);
            } else {
                set_icon(b, "pan-down-symbolic", "▾");
                if let Some(d) = file.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::write(&file, "1");
            }
        });
    }
    let close_btn = button(&tr("Close"), Some("suggested-action"));
    close_btn.set_visible(false);
    let btns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    btns.set_halign(gtk::Align::Center);
    btns.append(&pause_btn);
    btns.append(&cancel_btn);
    btns.append(&close_btn);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.set_margin_top(18);
    body.set_margin_bottom(24);
    body.set_margin_start(24);
    body.set_margin_end(24);
    for w in [
        status.upcast_ref::<gtk::Widget>(),
        current.upcast_ref(),
        bar_row.upcast_ref(),
        revealer.upcast_ref(),
        row1.upcast_ref(),
        row2.upcast_ref(),
        errors_lbl.upcast_ref(),
        btns.upcast_ref(),
    ] {
        body.append(w);
    }
    btns.set_margin_top(8);

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());
    tv.set_content(Some(&body));
    win.set_content(Some(&tv));

    let ctl = Control::new();
    {
        let ctl = ctl.clone();
        win.connect_close_request(move |_| {
            ctl.cancel();
            glib::Propagation::Proceed
        });
    }
    {
        let ctl = ctl.clone();
        let cancel_btn2 = cancel_btn.clone();
        cancel_btn.connect_clicked(move |_| {
            ctl.cancel();
            cancel_btn2.set_sensitive(false);
        });
    }
    let paused = Rc::new(std::cell::Cell::new(false));
    {
        let ctl = ctl.clone();
        let paused = paused.clone();
        let status = status.clone();
        pause_btn.connect_clicked(move |b| {
            let now = !paused.get();
            paused.set(now);
            ctl.set_paused(now);
            let (icon, glyph, tip) = if now {
                ("media-playback-start-symbolic", "▶", tr("Resume"))
            } else {
                ("media-playback-pause-symbolic", "⏸", tr("Pause"))
            };
            set_icon(b, icon, glyph);
            b.set_tooltip_text(Some(&tip));
            if now {
                status.set_label(&tr("Paused"));
            }
        });
    }
    {
        let win = win.clone();
        close_btn.connect_clicked(move |_| win.close());
    }
    win.present();

    let sources = p.sources;
    let dest_opt = p.dest;
    let win2 = win.clone();
    glib::spawn_future_local(async move {
        let _hold = hold;
        let dest = match dest_opt {
            Some(d) => d,
            None => {
                let dlg = gtk::FileDialog::builder()
                    .title(match mode {
                        Mode::Copy => tr("Copy to which folder?"),
                        Mode::Move => tr("Move to which folder?"),
                    })
                    .modal(true)
                    .build();
                if let Some(first) = sources.first().and_then(|s| s.parent()) {
                    dlg.set_initial_folder(Some(&gtk::gio::File::for_path(first)));
                }
                match dlg.select_folder_future(Some(&win2)).await {
                    Ok(f) => match f.path() {
                        Some(p) => p,
                        None => {
                            win2.close();
                            return;
                        }
                    },
                    Err(_) => {
                        win2.close();
                        return;
                    }
                }
            }
        };

        let dest_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dest.display().to_string());
        let args = [("n", n.to_string()), ("dest", dest_name)];
        let title = match mode {
            Mode::Copy => trn("Copying {n} item to “{dest}”", "Copying {n} items to “{dest}”", n, &args),
            Mode::Move => trn("Moving {n} item to “{dest}”", "Moving {n} items to “{dest}”", n, &args),
        };
        status.set_label(&title);

        // Sample the speed twice a second so pauses show up as a flat line.
        {
            let (data, area) = (graph_data.clone(), graph.clone());
            let (paused, last_speed, running) = (paused.clone(), last_speed.clone(), running.clone());
            let t0 = Instant::now();
            glib::timeout_add_local(Duration::from_millis(500), move || {
                if !running.get() {
                    return glib::ControlFlow::Break;
                }
                let v = if paused.get() { 0.0 } else { last_speed.get() };
                let mut d = data.borrow_mut();
                d.push_back((t0.elapsed().as_secs_f64(), v));
                while d.len() > 400 {
                    d.pop_front();
                }
                drop(d);
                area.queue_draw();
                glib::ControlFlow::Continue
            });
        }

        let (tx, rx) = async_channel::unbounded::<Msg>();
        let job = Job {
            sources,
            dest,
            mode,
            copy_label: tr("copy"),
            msg_inside: tr("the destination is inside the source folder"),
            msg_is_dir: tr("a folder with this name already exists"),
        };
        let c2 = ctl.clone();
        std::thread::spawn(move || engine::run(job, c2, tx));

        while let Ok(msg) = rx.recv().await {
            match msg {
                Msg::Scanning => {}
                Msg::Progress(pr) => {
                    let frac = if pr.total > 0 { pr.done as f64 / pr.total as f64 } else { 0.0 };
                    bar.set_fraction(frac.min(1.0));
                    current.set_label(&pr.current);
                    bytes_lbl.set_label(&trf(
                        "{a} of {b}",
                        &[("a", human_bytes(pr.done as f64)), ("b", human_bytes(pr.total as f64))],
                    ));
                    files_lbl.set_label(&trf(
                        "{a} of {b} files",
                        &[("a", pr.files_done.to_string()), ("b", pr.files_total.to_string())],
                    ));
                    if !paused.get() {
                        last_speed.set(pr.speed);
                        if pr.speed > 0.0 {
                            speed_lbl.set_label(&format!("{}/s", human_bytes(pr.speed)));
                            let left = pr.total.saturating_sub(pr.done) as f64 / pr.speed;
                            eta_lbl.set_label(&trf(
                                "{t} remaining",
                                &[("t", human_time(Duration::from_secs_f64(left)))],
                            ));
                        } else {
                            speed_lbl.set_label("");
                            eta_lbl.set_label("");
                        }
                    }
                }
                Msg::Conflict { name, reply } => {
                    let dlg = adw::AlertDialog::new(
                        Some(&tr("File already exists")),
                        Some(&trf(
                            "“{name}” already exists in the destination folder. What do you want to do?",
                            &[("name", name)],
                        )),
                    );
                    dlg.add_responses(&[
                        ("cancel", &tr("Cancel")),
                        ("skip", &tr("Skip")),
                        ("both", &tr("Keep both")),
                        ("replace", &tr("Replace")),
                    ]);
                    dlg.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
                    dlg.set_default_response(Some("both"));
                    dlg.set_close_response("cancel");
                    let all = gtk::CheckButton::with_label(&tr("Apply to all"));
                    dlg.set_extra_child(Some(&all));
                    let r = dlg.choose_future(Some(&win2)).await;
                    let d = match r.as_str() {
                        "skip" => Decision::Skip,
                        "both" => Decision::KeepBoth,
                        "replace" => Decision::Replace,
                        _ => Decision::Cancel,
                    };
                    let _ = reply.send((d, all.is_active()));
                }
                Msg::Finished { errors, cancelled, bytes, files, elapsed } => {
                    running.set(false);
                    // Close the graph with a final point at the last known speed.
                    {
                        let mut d = graph_data.borrow_mut();
                        if let Some(&(t, v)) = d.back() {
                            d.push_back((t + 0.2, v));
                        }
                    }
                    graph.queue_draw();
                    pause_btn.set_visible(false);
                    cancel_btn.set_visible(false);
                    close_btn.set_visible(true);
                    close_btn.grab_focus();
                    speed_lbl.set_label("");
                    eta_lbl.set_label("");
                    current.set_label("");
                    let nerr = errors.len() as u32;
                    if cancelled {
                        status.set_label(&tr("Cancelled"));
                    } else {
                        bar.set_fraction(1.0);
                        if nerr == 0 {
                            status.set_label(&tr("Completed"));
                        } else {
                            status.set_label(&trn(
                                "Completed with {n} error",
                                "Completed with {n} errors",
                                nerr,
                                &[("n", nerr.to_string())],
                            ));
                        }
                    }
                    bytes_lbl.set_label(&trf(
                        "{files} files, {size} in {time} (average {speed}/s)",
                        &[
                            ("files", files.to_string()),
                            ("size", human_bytes(bytes as f64)),
                            ("time", human_time(elapsed)),
                            (
                                "speed",
                                human_bytes(bytes as f64 / elapsed.as_secs_f64().max(0.001)),
                            ),
                        ],
                    ));
                    files_lbl.set_label("");
                    if !errors.is_empty() {
                        let mut t = errors.iter().take(6).cloned().collect::<Vec<_>>().join("\n");
                        if errors.len() > 6 {
                            t.push_str("\n…");
                        }
                        errors_lbl.set_label(&t);
                        errors_lbl.set_visible(true);
                    }
                    break;
                }
            }
        }
    });
}
