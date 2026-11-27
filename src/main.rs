mod clash;
mod engine;
mod i18n;
mod ui;

use adw::prelude::*;
use engine::Mode;
use i18n::tr;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const APP_ID: &str = "org.ferry.Ferry";

fn usage() {
    eprintln!("{}", tr("Usage: ferry <copy|move> [--to FOLDER] FILE..."));
    eprintln!("{}", tr("If --to is omitted a folder chooser is shown."));
}

/// Parses the arguments after the program name; relative paths are resolved
/// against `cwd`, the folder of the process that was launched.
fn parse(args: &[String], cwd: &Path) -> Option<ui::Params> {
    let mut args = args.iter();
    let mode = match args.next().map(String::as_str) {
        Some("copy") => Mode::Copy,
        Some("move") => Mode::Move,
        _ => return None,
    };
    let mut dest: Option<PathBuf> = None;
    let mut sources: Vec<PathBuf> = Vec::new();
    while let Some(a) = args.next() {
        if a == "--to" {
            dest = args.next().map(|d| cwd.join(d));
        } else if let Some(d) = a.strip_prefix("--to=") {
            dest = Some(cwd.join(d));
        } else {
            sources.push(cwd.join(a));
        }
    }
    (!sources.is_empty()).then_some(ui::Params { sources, dest, mode })
}

fn main() -> std::process::ExitCode {
    i18n::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--version" | "-V")) {
        println!("ferry {}", env!("CARGO_PKG_VERSION"));
        return std::process::ExitCode::SUCCESS;
    }
    if parse(&args, Path::new(".")).is_none() {
        usage();
        return std::process::ExitCode::from(2);
    }

    // One instance only: later launches hand their command line to the first,
    // which queues it.
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk::gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let window: RefCell<Option<Rc<ui::Window>>> = RefCell::new(None);
    app.connect_command_line(move |app, cmd| {
        let args: Vec<String> = cmd
            .arguments()
            .iter()
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let cwd = cmd.cwd().unwrap_or_else(|| PathBuf::from("/"));
        let Some(params) = parse(&args, &cwd) else {
            return gtk::glib::ExitCode::from(2);
        };
        let mut window = window.borrow_mut();
        gtk::Window::set_default_icon_name(APP_ID);
        if window.as_ref().is_none_or(|w| w.is_closed()) {
            *window = Some(ui::Window::new(app));
        }
        if let Some(w) = window.as_ref() {
            w.submit(params);
        }
        gtk::glib::ExitCode::SUCCESS
    });
    let code = app.run();
    std::process::ExitCode::from(code.get())
}
