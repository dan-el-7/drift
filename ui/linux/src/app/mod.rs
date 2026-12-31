mod core;
mod desktop;
mod digits;
mod history;
mod looks;
mod paint;
mod pill;
mod settings;
mod stage;
mod style;
mod transfer;
mod window;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::{gdk, gio, glib, prelude::*};

const APP_ID: &str = "io.github.dan_el_7.Drift";

/// Dev switches, as on Windows: `--mock` runs against a scripted core, `--demo` plays a tour, `--pin 1234`
/// fixes the code, `--reduced` turns motion off, `--light`/`--dark` pick the theme, and
/// `--shots DIR FROM TO FPS` saves the window's frames (it works on a hidden display).
#[derive(Default, Clone)]
pub struct Args {
    list: Vec<String>,
}

impl Args {
    pub fn has(&self, name: &str) -> bool {
        self.list.iter().any(|a| a == name)
    }
    /// What follows a switch, up to the next one.
    pub fn after(&self, name: &str) -> &[String] {
        let rest = self.list.iter().position(|a| a == name).map_or(&[][..], |i| &self.list[i + 1..]);
        &rest[..rest.iter().position(|a| a.starts_with("--")).unwrap_or(rest.len())]
    }
}

pub fn run() {
    let args = Args { list: std::env::args().skip(1).collect() };
    let mock = args.has("--mock");
    // One Drift at a time (two would fight over Bluetooth): a second start hands its files to the first.
    let app = adw::Application::builder()
        .application_id(if mock { format!("{APP_ID}.Mock") } else { APP_ID.into() })
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let win: Rc<RefCell<Option<window::Win>>> = Rc::default();
    app.connect_startup(|_| style::load_fonts());
    app.connect_command_line(move |app, line| {
        let list: Vec<_> = line.arguments().into_iter().skip(1).collect();
        let args = Args { list: list.iter().map(|a| a.to_string_lossy().into_owned()).collect() };
        let known = win.borrow().clone();
        let first = known.is_none();
        let w = known.unwrap_or_else(|| {
            let w = window::Win::new(app, &args);
            win.replace(Some(w.clone()));
            w
        });
        // `drift-gtk --send FILE...`, or files from a file manager
        let at = list.iter().position(|a| a == "--send").map(|i| i + 1).or_else(|| list.iter().position(|a| !a.to_string_lossy().starts_with("--")).filter(|i| *i == 0));
        let paths: Vec<PathBuf> = at.map(|i| list[i..].iter().filter_map(|a| line.create_file_for_arg(a).path()).filter(|p| p.exists()).collect()).unwrap_or_default();
        if !(first && args.has("--background")) || !paths.is_empty() {
            w.summon();
        }
        if !paths.is_empty() {
            w.choose_device(paths, false);
        }
        glib::ExitCode::SUCCESS
    });
    let argv: Vec<String> = std::env::args().collect();
    app.run_with_args(&argv);
}

/// The theme's CSS, kept in step with the desktop's light or dark setting.
fn follow_theme(args: &Args, changed: impl Fn() + 'static) {
    let provider = gtk::CssProvider::new();
    let display = gdk::Display::default().expect("a display");
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let m = adw::StyleManager::default();
    if args.has("--light") {
        m.set_color_scheme(adw::ColorScheme::ForceLight);
    } else if args.has("--dark") {
        m.set_color_scheme(adw::ColorScheme::ForceDark);
    }
    style::apply(&provider, m.is_dark());
    m.connect_dark_notify(move |m| {
        style::apply(&provider, m.is_dark());
        changed();
    });
}
