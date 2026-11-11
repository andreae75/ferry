mod engine;
mod i18n;
mod ui;

use adw::prelude::*;
use engine::Mode;
use i18n::tr;
use std::path::PathBuf;

const APP_ID: &str = "org.ferry.Ferry";

fn usage() {
    eprintln!("{}", tr("Usage: ferry <copy|move> [--to FOLDER] FILE..."));
    eprintln!("{}", tr("If --to is omitted a folder chooser is shown."));
}

fn main() -> std::process::ExitCode {
    i18n::init();
    let mut args = std::env::args().skip(1);
    let mode = match args.next().as_deref() {
        Some("copy") => Mode::Copy,
        Some("move") => Mode::Move,
        Some("--version") | Some("-V") => {
            println!("ferry {}", env!("CARGO_PKG_VERSION"));
            return std::process::ExitCode::SUCCESS;
        }
        _ => {
            usage();
            return std::process::ExitCode::from(2);
        }
    };
    let mut dest: Option<PathBuf> = None;
    let mut sources: Vec<PathBuf> = Vec::new();
    while let Some(a) = args.next() {
        if a == "--to" {
            dest = args.next().map(PathBuf::from);
        } else if let Some(d) = a.strip_prefix("--to=") {
            dest = Some(PathBuf::from(d));
        } else {
            sources.push(PathBuf::from(a));
        }
    }
    if sources.is_empty() {
        usage();
        return std::process::ExitCode::from(2);
    }

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let params = std::cell::RefCell::new(Some(ui::Params { sources, dest, mode }));
    app.connect_activate(move |app| {
        if let Some(p) = params.borrow_mut().take() {
            ui::build(app, p);
        }
    });
    let code = app.run_with_args(&["ferry"]);
    std::process::ExitCode::from(code.get())
}
