//! What Drift asks of the desktop: start at sign-in, turn Bluetooth off and on, install its own helper.
use std::path::{Path, PathBuf};
use std::time::Duration;

use gtk::{gio, glib, prelude::*};

use super::APP_ID;

pub fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

async fn call(bus: gio::BusType, dest: &str, path: &str, iface: &str, method: &str, args: glib::Variant) -> Result<glib::Variant, glib::Error> {
    gio::bus_get_future(bus).await?.call_future(Some(dest), path, iface, method, Some(&args), None, gio::DBusCallFlags::NONE, 15_000).await
}

/// Path and properties of the adapters in BlueZ's GetManagedObjects answer, `(a{oa{sa{sv}}})`.
pub fn bluetooth_adapters(answer: &glib::Variant) -> Vec<(String, glib::VariantDict)> {
    let mut out = Vec::new();
    for object in answer.child_value(0).iter() {
        for iface in object.child_value(1).iter() {
            if iface.child_value(0).str() == Some("org.bluez.Adapter1") {
                out.push((object.child_value(0).str().unwrap_or_default().to_string(), glib::VariantDict::new(Some(&iface.child_value(1)))));
            }
        }
    }
    out
}

/// Every Bluetooth adapter that's on goes off and on again. False if there was none.
pub async fn restart_bluetooth() -> Result<bool, glib::Error> {
    const BLUEZ: &str = "org.bluez";
    let all = call(gio::BusType::System, BLUEZ, "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects", ().to_variant()).await?;
    let adapters: Vec<String> = bluetooth_adapters(&all).into_iter().filter(|(_, a)| a.lookup::<bool>("Powered").ok().flatten() == Some(true)).map(|(path, _)| path).collect();
    let power = |path: String, on: bool| async move {
        let args = ("org.bluez.Adapter1", "Powered", on.to_variant().to_variant());
        let args = glib::Variant::tuple_from_iter([args.0.to_variant(), args.1.to_variant(), args.2]);
        call(gio::BusType::System, BLUEZ, &path, "org.freedesktop.DBus.Properties", "Set", args).await
    };
    for a in &adapters {
        power(a.clone(), false).await?;
    }
    glib::timeout_future(Duration::from_millis(1500)).await;
    for a in &adapters {
        // busy for a moment after going off; never leave it off
        let mut r = power(a.clone(), true).await;
        for _ in 0..5 {
            if r.is_ok() {
                break;
            }
            glib::timeout_future(Duration::from_millis(700)).await;
            r = power(a.clone(), true).await;
        }
        r?;
    }
    Ok(!adapters.is_empty())
}

/// The Direct helper's files that came with this Drift, where root outside of it can read them.
fn helper_files() -> Option<PathBuf> {
    if let Some(inside) = appimage_dir().map(|d| d.join("usr/share/drift-direct")) {
        // an AppImage is mounted for its user alone: not even root can look inside
        let out = glib::user_runtime_dir().join("drift-direct");
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).ok()?;
        for f in std::fs::read_dir(inside).ok()?.flatten() {
            std::fs::copy(f.path(), out.join(f.file_name())).ok()?;
        }
        return Some(out);
    }
    app_path(&std::fs::read_to_string("/.flatpak-info").ok()?).map(|p| p.join("share/drift-direct")).filter(|_| Path::new("/app/share/drift-direct/setup.sh").exists())
}

fn app_path(info: &str) -> Option<PathBuf> {
    info.lines().find_map(|l| l.strip_prefix("app-path=")).map(PathBuf::from)
}

/// Where this AppImage is mounted, if that's how Drift runs.
fn appimage_dir() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE")?;
    std::env::var_os("APPDIR").map(PathBuf::from)
}

/// How asking for the helper's setup went.
#[derive(Debug, PartialEq)]
pub enum Setup {
    Done,
    /// The password window was closed.
    Cancelled,
    Failed,
    /// This Drift didn't bring the helper (a build of your own): install.sh has it.
    NotHere,
}

/// Runs the helper's setup.sh as root, outside the sandbox: `install`, or `open` to let phones through the firewall. The
/// desktop asks for the password.
pub async fn helper_setup(what: &str) -> Setup {
    let Some(files) = helper_files() else { return Setup::NotHere };
    let setup = files.join("setup.sh");
    let args: &[&str] = if in_flatpak() { &["flatpak-spawn", "--host", "pkexec", "/bin/sh"] } else { &["pkexec", "/bin/sh"] };
    let argv: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsStr::new).chain([setup.as_os_str(), what.as_ref()]).collect();
    let run = async {
        let p = gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE)?;
        p.wait_future().await?;
        Ok::<_, glib::Error>(if p.has_exited() { p.exit_status() } else { -1 })
    };
    match run.await {
        Ok(0) => Setup::Done,
        Ok(126) => Setup::Cancelled, // pkexec: dismissed
        Ok(code) => {
            eprintln!("drift: the helper's setup ended with {code}");
            Setup::Failed
        }
        Err(e) => {
            eprintln!("drift: the helper's setup didn't start: {e}");
            Setup::Failed
        }
    }
}

fn autostart_file() -> PathBuf {
    glib::user_config_dir().join("autostart").join(format!("{APP_ID}.desktop"))
}

/// Start Drift (in the background) when the user signs in. A sandboxed app asks the desktop's portal;
/// others put a file where every desktop looks.
pub async fn open_at_sign_in(on: bool) -> Result<(), String> {
    if in_flatpak() {
        let options = glib::VariantDict::new(None);
        options.insert("reason", "Ready to receive as soon as you sign in.");
        options.insert("autostart", on);
        options.insert("background", true);
        options.insert("commandline", vec!["drift-gtk".to_string(), "--background".to_string()]);
        let args = glib::Variant::tuple_from_iter(["".to_variant(), options.end()]);
        return call(gio::BusType::Session, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Background", "RequestBackground", args)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string());
    }
    let file = autostart_file();
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    // an AppImage is itself the program to start; what's running now is in a folder that goes away
    let exe = match std::env::var_os("APPIMAGE") {
        Some(a) => PathBuf::from(a),
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let _ = std::fs::create_dir_all(file.parent().unwrap());
    std::fs::write(&file, entry(&exe)).map_err(|e| e.to_string())
}

fn entry(exe: &Path) -> String {
    // the Desktop Entry spec's quoting
    let mut quoted = String::new();
    for c in exe.to_string_lossy().chars() {
        match c {
            '"' | '`' | '$' => quoted.extend(['\\', '\\', c]),
            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    format!("[Desktop Entry]\nType=Application\nName=Drift\nExec=\"{quoted}\" --background\nIcon={APP_ID}\nX-GNOME-Autostart-enabled=true\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapters_are_found_in_bluezs_answer() {
        let text = "({objectpath '/org/bluez': {'org.bluez.AgentManager1': @a{sv} {}}, '/org/bluez/hci0': {'org.freedesktop.DBus.Properties': {}, 'org.bluez.Adapter1': {'Alias': <'My PC'>, 'Powered': <true>}}, '/org/bluez/hci0/dev_1': {'org.bluez.Device1': {'Alias': <'Buds'>}}},)";
        let v = glib::Variant::parse(Some(glib::VariantTy::new("(a{oa{sa{sv}}})").unwrap()), text).unwrap();
        let a = bluetooth_adapters(&v);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].0, "/org/bluez/hci0");
        assert_eq!(a[0].1.lookup::<String>("Alias").unwrap().as_deref(), Some("My PC"));
        assert_eq!(a[0].1.lookup::<bool>("Powered").unwrap(), Some(true));
    }

    #[test]
    fn the_apps_folder_outside_the_sandbox() {
        let info = "[Application]\nname=x\n\n[Instance]\ninstance-id=1\napp-path=/home/a b/.local/share/flatpak/app/x/files\nruntime-path=/y\n";
        assert_eq!(app_path(info), Some(PathBuf::from("/home/a b/.local/share/flatpak/app/x/files")));
        assert_eq!(app_path("[Instance]\n"), None);
    }

    #[test]
    fn a_path_with_odd_characters_still_starts() {
        assert!(entry(Path::new("/opt/my apps/drift-gtk")).contains("\nExec=\"/opt/my apps/drift-gtk\" --background\n"));
        assert!(entry(Path::new("/a$b/100%")).contains("Exec=\"/a\\\\$b/100%%\""));
    }
}
