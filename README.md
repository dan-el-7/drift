# Drift

Quick Share for Windows and Linux, made to be quick.

Drift sends files between your PC and any Android phone using Google's Quick Share protocol, so it works with the share sheet you already have. When both sides run Drift, it skips your Wi-Fi network and opens a direct link between the two devices instead. In my tests that's 100+ MB/s on 5 GHz with the phone near the laptop, even for videos, which don't compress. LocalSend on the same Wi-Fi did 9.

<p align="center"><img src="docs/drift.png" alt="Drift on Windows (home, sending over a direct link at 106 MB/s) and the same transfer on Android" width="900"></p>

## Get it

Grab the latest build from [Releases](https://github.com/dan-el-7/drift/releases/latest).

- **Windows 10 or 11 (64-bit):** run `Drift-win-Setup.exe`. It isn't code-signed yet, so SmartScreen will warn you. Click **More info → Run anyway**.
- **Linux (64-bit):** run this. It installs the app as a Flatpak, plus a small helper for the direct link (it asks for your password; add `-s -- --no-direct` after `sh` to skip it). The same command updates Drift.

  ```sh
  curl -fsSL https://driftshare.pages.dev/install.sh | sh
  ```

  There's also an AppImage in the release, for recent distros (Debian 13, Ubuntu 25.04, Fedora 42 or newer). It doesn't update itself.
- **Android 12 or newer (optional):** install `Drift-android.apk` and allow installs from your browser or file manager when asked. You don't need it to receive from a phone, since stock Quick Share talks to Drift fine. It's what turns on the fast direct link.

## Using it

- **Receive.** Leave Drift open (or in the tray). On the phone, share something → Quick Share → pick your PC. Check the code matches, then accept.
- **Send.** Drop files or folders onto the window, or click **Send**, and tap a device.
- **Phone to phone.** With Drift open on both, they find each other and open the same direct link. They don't need to be on the same Wi-Fi, or on any.
- **Trust a device.** On a request from a Drift device, choose **Always accept** and it won't ask again.
- **If the link drops**, the transfer picks up where it stopped instead of starting over (Drift to Drift).
- **Pick how it connects** in Settings: Direct, Dual (the direct link and your Wi-Fi together) or Wi-Fi only. Compression is under there too, and it leaves photos and videos alone.
- **Activity** remembers what you sent and received, and which files didn't make it.
- **On Android** there's a Quick Settings tile that makes you visible for 10 minutes, and Drift shows up in the share sheet and in "Open with".

If something gets stuck, Settings has **Restart Bluetooth** (on the PC) and a Wi-Fi Direct **Reset pairing** (on Windows and Android). Turning Bluetooth off and on fixes most of the rest.

On Windows, quit Google's own Quick Share app while using Drift, or phones may find it instead.

## If something goes wrong

Drift keeps the logs of the current session and the three before it (`core.log`, then `core.1.log` and up).

Settings has it at the very bottom: **Show log** on Windows and Linux, **Share log** on Android.

Open an [issue](https://github.com/dan-el-7/drift/issues) with what you did and attach the logs. They include your device names and local IP addresses, so look them over before posting.

## Building

You'll need Rust (stable), the .NET 10 SDK and, for the phone app, Android Studio's SDK + NDK and [`cargo-ndk`](https://github.com/bbqsrc/cargo-ndk) (`rustup target add aarch64-linux-android`).

```sh
cargo build --release -p drift-ffi                     # the core
dotnet build ui/windows -c Release -p:Platform=x64      # the Windows app; copy target/release/drift_ffi.dll next to Drift.exe
cargo build --release -p drift-linux                   # the Linux app (needs GTK 4.16 and libadwaita)
cd android && ./gradlew assembleDebug                   # the Android app (builds the core through cargo-ndk)
```

`installer/release.ps1` builds the Windows installer with [Velopack](https://velopack.io). `cargo run -p drift` is a small command-line client that's handy for poking at the protocol.

## Thanks

Drift is its own implementation, but it wouldn't exist without the people who figured out Quick Share first:

- [NearDrop](https://github.com/grishka/NearDrop) by grishka, whose write-up of the protocol made all of this approachable.
- [rquickshare](https://github.com/Martichou/rquickshare) by Martichou, for showing a Rust take on it.
- The protocol definitions in `proto/` come from Google's [nearby](https://github.com/google/nearby) and [ukey2](https://github.com/google/ukey2) (Apache 2.0).
- [Geist](https://vercel.com/font) by Vercel for the type (OFL).

Not affiliated with Google. Quick Share is a trademark of Google LLC.

## License

[Apache 2.0](LICENSE). See [NOTICE](NOTICE) for third-party bits.
