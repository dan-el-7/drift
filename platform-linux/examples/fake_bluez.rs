//! The pretend BlueZ as a program: `DBUS_SYSTEM_BUS_ADDRESS=... fake_bluez SOCKET`. Point Drift (built with
//! `--features diag`) at the same bus, and DRIFT_FAKE_RFCOMM at SOCKET.
#[cfg(target_os = "linux")]
#[path = "../tests/fake/mod.rs"]
mod fake;

#[cfg(target_os = "linux")]
#[tokio::main]
async fn main() {
    let bus = std::env::var("DBUS_SYSTEM_BUS_ADDRESS").expect("DBUS_SYSTEM_BUS_ADDRESS: a private bus");
    let calls = std::env::args_os().nth(1).expect("a socket path");
    let (_c, _s) = fake::start(&bus, calls.as_ref()).await.expect("the bus");
    println!("ready");
    std::future::pending::<()>().await
}

#[cfg(not(target_os = "linux"))]
fn main() {}
