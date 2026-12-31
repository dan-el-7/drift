//! Colours, fonts and CSS. Colours come from design/tokens.json; sizes follow `ui/windows/App.xaml`.
use std::cell::Cell;
use std::fmt::Write;

use gtk::{gdk, prelude::*};

use super::looks::Palette;
use super::stage::Sp;

thread_local!(static PALETTE: Cell<Option<Palette>> = const { Cell::new(None) });

pub fn palette() -> Palette {
    PALETTE.get().unwrap_or_else(|| load_palette(true))
}

fn load_palette(dark: bool) -> Palette {
    let t: serde_json::Value = serde_json::from_str(drift_design::TOKENS_JSON).expect("tokens.json is valid");
    let c = &t["color"][if dark { "dark" } else { "light" }];
    let get = |k: &str| gdk::RGBA::parse(c[k].as_str().expect("a colour")).expect("a colour");
    Palette { ink: get("fg"), paper: get("bg"), g1: get("grey1"), g2: get("grey2") }
}

/// Geist and Geist Mono travel inside the program; Pango reads fonts from files, so they go in the cache.
pub fn load_fonts() {
    let dir = gtk::glib::user_cache_dir().join("drift/fonts");
    let _ = std::fs::create_dir_all(&dir);
    let map = pangocairo::FontMap::default();
    for (name, data) in [
        ("Geist-Variable.ttf", &include_bytes!("../../../windows/Assets/Fonts/Geist-Variable.ttf")[..]),
        ("GeistMono-Variable.ttf", &include_bytes!("../../../windows/Assets/Fonts/GeistMono-Variable.ttf")[..]),
    ] {
        let path = dir.join(name);
        if std::fs::read(&path).ok().as_deref() != Some(data) {
            let _ = std::fs::write(&path, data);
        }
        if let Err(e) = map.add_font_file(&path) {
            eprintln!("drift: {name}: {e}"); // the system font stands in
        }
    }
}

/// The settle spring as 41 keyframes over 520 ms: the prototype's `--settle-ease`.
fn settle(css: &mut String, name: &str, frame: impl Fn(f64) -> String) {
    let mut s = Sp::new(0.0, "settle");
    s.go(1.0);
    let _ = write!(css, "@keyframes {name} {{");
    for i in 0..=40 {
        let k = if i == 40 { 1.0 } else { s.x };
        let _ = write!(css, "{}% {{ {} }}", i as f64 * 2.5, frame(k));
        s.step(0.52 / 40.0, false);
    }
    css.push('}');
}

/// Windows and Android draw small text a little heavier than its outlines, GTK draws just the outlines: at the
/// same weight Geist came out 11-17 % thinner here (measured on the same words, 30 Dec 2026). It's a variable
/// font, so the difference is made up in weight; a hair of tracking takes back the width that adds.
fn weigh(css: &str) -> String {
    let mut out = css.to_string();
    for w in [400, 500, 600] {
        // the axis itself: as a plain weight it's rounded to the next hundred
        out = out.replace(&format!("font-weight: {w};"), &format!("font-weight: {w}; font-variation-settings: \"wght\" {};", w + HEAVIER));
    }
    out
}
const HEAVIER: u32 = 70;

pub fn apply(provider: &gtk::CssProvider, dark: bool) {
    let p = load_palette(dark);
    PALETTE.set(Some(p));
    let hex = |c: gdk::RGBA| format!("#{:02x}{:02x}{:02x}", (c.red() * 255.0).round() as u8, (c.green() * 255.0).round() as u8, (c.blue() * 255.0).round() as u8);
    let mut css = weigh(CSS).replace("$fg", &hex(p.ink)).replace("$bg", &hex(p.paper)).replace("$g1", &hex(p.g1)).replace("$g2", &hex(p.g2));
    // two names for each, so the same motion can start again on the same widget
    for n in ["a", "b"] {
        settle(&mut css, &format!("rise-{n}"), |k| format!("opacity: {k:.4}; transform: translateY({:.3}px);", 7.0 * (1.0 - k)));
        settle(&mut css, &format!("notice-{n}"), |k| format!("transform: translateY({:.3}px) scale({:.4});", -8.0 * (1.0 - k), 0.98 + 0.02 * k));
    }
    settle(&mut css, "sheet", |k| format!("transform: translateY({:.3}px);", 14.0 * (1.0 - k)));
    settle(&mut css, "chip", |k| format!("opacity: {k:.4}; transform: translateY({:.3}px) scale({:.4});", 6.0 * (1.0 - k), 0.96 + 0.04 * k));
    provider.load_from_string(&css);
}

const CSS: &str = r#"
window.drift { background: $bg; color: $fg; border-radius: 14px; font-family: "Geist"; font-weight: 400; font-size: 13px; letter-spacing: -0.1px; }
.d { all: unset; }
.g1 { color: $g1; }
.med { font-weight: 500; }
.mono { font-family: "Geist Mono"; font-size: 10.5px; letter-spacing: 0.42px; color: $g1; }

.mono.ink { color: $fg; }

.mark, .crumb { font-size: 15px; font-weight: 600; letter-spacing: -0.75px; }
.crumb { letter-spacing: -0.62px; }
.meta { font-family: "Geist Mono"; font-size: 10.5px; font-weight: 500; letter-spacing: 0.63px; color: $g1; }
.headline { font-size: 21px; font-weight: 500; letter-spacing: -0.9px; line-height: 25.2px; }
.subline { font-size: 13px; line-height: 19.5px; color: $g1; }
.num { font-size: 24px; font-weight: 600; letter-spacing: -0.9px; line-height: 28px; }
.small { font-size: 12px; color: $g1; }

button.glyph, button.winglyph { min-width: 30px; min-height: 30px; border-radius: 15px; color: $g1; }
button.winglyph { min-width: 22px; min-height: 22px; border-radius: 11px; font-size: 14px; }
button.glyph:hover, button.winglyph:hover { background: alpha(currentColor, 0.18); }
button.glyph:active, button.winglyph:active { background: alpha(currentColor, 0.3); }
button.winglyph.min { margin-right: -2px; }
button.back { color: $fg; }

/* Outlines are one pixel: on a curve that pixel is shared by two, each at half strength, which looks thin and broken
   beside the straight parts (worst at 100 %). Half a pixel of the same colour inside fills it up (outside, it shows as a
   notch where the curve touches the edge). */
button.dpill { min-height: 35px; padding: 0 17px; border: 1px solid $g1; box-shadow: inset 0 0 0 0.5px alpha($g1, 0.6); border-radius: 18.5px; font-size: 13px; font-weight: 500; color: $fg; transition: transform 120ms ease-out; }
button.dpill:hover { border-color: $fg; }
button.dpill:active { transform: scale(0.96); }
button.dpill.solid { background: $fg; color: $bg; border-color: $fg; box-shadow: none; }
button.dpill.over { color: $bg; border-color: $bg; }
button.dpill.over.solid { background: $bg; color: $fg; }
button.dpill:disabled { opacity: 0.35; }

button.bare:hover { background: alpha($fg, 0.06); }
button.bare:active { background: alpha($fg, 0.12); }
button.node { border-radius: 12px; padding: 0 4px 4px 4px; }
button.node label.name { font-size: 12px; font-weight: 500; }
button.hit { border-radius: 18.5px; }
button.hit:hover { background: alpha($bg, 0.08); }
button.hit.x { color: $g1; }
button.hit.x:hover { background: alpha($fg, 0.06); }
button.chip { min-height: 26px; padding: 0 10px 0 7px; border: 1px solid $g2; box-shadow: inset 0 0 0 0.5px alpha($g2, 0.6); border-radius: 14px; background: $bg; font-size: 11.5px; font-weight: 500; animation: chip 420ms linear; }
button.chip:hover { background: mix($bg, $fg, 0.06); }
button.link { font-size: 12px; font-weight: 500; border-radius: 4px; margin-top: 3px; text-decoration: underline; }
button.plain { font-size: 13px; padding: 5px 9px 6px 9px; border-radius: 12px; }

button.plain.flush { margin-left: -9px; }

button:focus-visible { outline: 2px solid $fg; outline-offset: 2px; }
.over button:focus-visible { outline-color: $bg; }

.row { border-bottom: 1px solid $g2; padding: 11px 8px; }
.row .sub { font-size: 11.5px; color: $g1; }
.setting { border-bottom: 1px solid $g2; padding: 14px 8px; }
.setting .note { font-size: 12px; color: $g1; }
entry.name { padding: 4px 0 10px; border-bottom: 1px solid $g2; border-radius: 0; font-size: 13px; caret-color: $fg; }
entry.name:focus-within { border-bottom-color: $fg; }
entry.name selection { background: alpha($fg, 0.25); }
.seg { border: 1px solid $g2; box-shadow: inset 0 0 0 0.5px alpha($g2, 0.6); border-radius: 16px; padding: 2px; }
.seg button { min-height: 26px; padding: 0 12px; border-radius: 13px; font-size: 12px; font-weight: 500; color: $g1; }
.seg button.on { background: $fg; color: $bg; }
button.toggle { min-width: 34px; min-height: 20px; border-radius: 10px; background: $g2; transition: background 200ms; }
button.toggle > box { min-width: 14px; min-height: 14px; margin: 0 3px; border-radius: 7px; background: $g1; transition: transform 250ms cubic-bezier(0.2, 0.75, 0.25, 1), background 200ms; }
button.toggle.on { background: $fg; }
button.toggle.on > box { background: $bg; transform: translateX(14px); }
.card { border: 1px solid $g2; box-shadow: inset 0 0 0 0.5px alpha($g2, 0.6); border-radius: 14px; }
.card button.mode { min-height: 52px; padding: 0 14px 0 38px; border-radius: 13px; }
.card .sub { font-size: 11.5px; color: $g1; }
.card button.mode:disabled { opacity: 0.4; }
.card .line { background: $g2; min-height: 1px; }
.card .zip { min-height: 52px; padding: 0 14px 0 38px; }

.notice { border: 1px solid $g2; box-shadow: inset 0 0 0 0.5px alpha($g2, 0.6); border-radius: 14px; background: $bg; padding: 10px 9px 10px 11px; }
.notice .title { font-size: 12.5px; font-weight: 500; }
.notice .detail { font-size: 11.5px; color: $g1; }
@keyframes fade-in { from { opacity: 0; } to { opacity: 1; } }
@keyframes fade-out { from { opacity: 1; } to { opacity: 0; } }
.notice.a { animation: fade-in 250ms ease, notice-a 520ms linear; }
.notice.b { animation: fade-in 250ms ease, notice-b 520ms linear; }
.notice.out, .sheet.out { animation: fade-out 200ms ease; opacity: 0; }
.sheet.in { animation: fade-in 250ms ease, sheet 520ms linear; }
.rise-a { animation: rise-a 520ms linear; }
.rise-b { animation: rise-b 520ms linear; }

.dragring { border: 2px solid $fg; border-radius: 14px; }
.sheet scrollbar { all: unset; }
.sheet scrollbar trough, .sheet scrollbar range { all: unset; }
.sheet scrollbar slider { all: unset; min-width: 2px; min-height: 40px; margin: 4px 3px; border-radius: 2px; background: $g1; }
.sheet undershoot, .sheet overshoot { background: none; box-shadow: none; }
.sheet undershoot.bottom { background-image: linear-gradient(to top, $bg, alpha($bg, 0) 28px); }

window.over .mark, window.over .crumb, window.over .headline, window.over button.back { color: $bg; }
window.over .meta, window.over .subline, window.over button.winglyph { color: $g2; }
"#;
