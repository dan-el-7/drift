//! Drift for Linux: GTK4 + libadwaita, as close to the Windows app as the toolkit allows.
#[cfg(target_os = "linux")]
mod app;

fn main() {
    #[cfg(target_os = "linux")]
    app::run();
    #[cfg(not(target_os = "linux"))]
    eprintln!("This is Drift's Linux app.");
}
