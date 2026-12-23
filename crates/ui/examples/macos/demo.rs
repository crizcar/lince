//! Launcher demo with a few fake results.
//!
//! Flags, all optional:
//!   --theme dark|light   for this process only
//!   --type TEXT          type it once the window is up, as key presses
//!   --down N             then move the selection N rows down
//!   --status TEXT        status line under the results
//!   --cycles N           show and hide N times first, to check memory
//!   --exit-after S       quit after S seconds (default: stay)

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lince_core::macos::on_main_after;
use lince_core::{Action, Activation, Cancel, Hit, Kind, Query};
use lince_ui::{Launcher, LauncherHost, LauncherOptions};
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
};
use objc2_foundation::{NSPoint, NSString};

struct Host {
    status: Option<String>,
}

const ITEMS: [(Kind, &str, &str); 8] = [
    (
        Kind::App,
        "Calculator",
        "/System/Applications/Calculator.app",
    ),
    (Kind::App, "Calendar", "/System/Applications/Calendar.app"),
    (Kind::App, "Safari", "/Applications/Safari.app"),
    (
        Kind::App,
        "System Settings",
        "/System/Applications/System Settings.app",
    ),
    (Kind::Folder, "Applications", "/Applications"),
    (
        Kind::File,
        "canción año nuevo.mp3",
        "/Users/Shared/música/canción año nuevo.mp3",
    ),
    (Kind::File, "notes.txt", "/private/etc/hosts"),
    (
        Kind::File,
        "Quarterly planning notes for the infrastructure and reliability teams, final reviewed version.txt",
        "/Users/Shared/a long folder name/another long folder name/and one more/quite deep/Quarterly planning notes.txt",
    ),
];

impl LauncherHost for Host {
    fn search(&self, query: &Query, limit: usize, _cancel: &Cancel) -> Vec<Hit> {
        let wanted = query.raw.to_lowercase();
        ITEMS
            .iter()
            .filter_map(|(kind, title, path)| {
                let at = title.to_lowercase().find(&wanted)?;
                let start = title[..at].chars().count();
                Some(Hit {
                    kind: *kind,
                    title: (*title).into(),
                    subtitle: (*path).into(),
                    score: 0,
                    matched: std::iter::once(start..start + wanted.chars().count()).collect(),
                    action: Action::OpenPath(PathBuf::from(path)),
                })
            })
            .take(limit)
            .collect()
    }

    fn activate(&self, hit: &Hit, how: Activation) {
        println!("ACTIVATE {how:?} {}", hit.title);
    }

    fn status_line(&self) -> Option<String> {
        self.status.clone()
    }
}

fn flag(name: &str) -> Option<String> {
    let mut args = std::env::args();
    args.find(|a| a == name)?;
    args.next()
}

/// Send a key press to our own window, as the system would.
fn press(code: u16, text: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(window) = app.keyWindow() else {
        println!("NO KEY WINDOW");
        return;
    };
    let text = NSString::from_str(text);
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags(0),
        0.0,
        window.windowNumber(),
        None,
        &text,
        &text,
        false,
        code,
    );
    if let Some(event) = event {
        app.sendEvent(&event);
    }
}

pub fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    if let Some(theme) = flag("--theme") {
        // SAFETY: AppKit constants.
        let name = unsafe {
            if theme == "dark" {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        app.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    }
    let launcher = Launcher::new(
        Arc::new(Host {
            status: flag("--status"),
        }),
        LauncherOptions {
            max_results: 8,
            width: 680,
            placeholder: "Busca apps y archivos".into(),
            no_results: "Sin resultados".into(),
            kind_labels: ["App".into(), "Archivo".into(), "Carpeta".into()],
        },
    )
    .expect("launcher");
    // Lives as long as the process, so timers can use it.
    let launcher: &'static Launcher = Box::leak(Box::new(launcher));

    let mut delay = Duration::from_millis(500);
    let mut then = |ms: u64, f: Box<dyn Fn(&Launcher) + Send>| {
        delay += Duration::from_millis(ms);
        let at = launcher as *const Launcher as usize;
        // SAFETY: never freed, and only used on the main thread.
        on_main_after(delay, move || f(unsafe { &*(at as *const Launcher) }));
    };
    let cycles: u32 = flag("--cycles").and_then(|n| n.parse().ok()).unwrap_or(0);
    for _ in 0..cycles {
        then(120, Box::new(|l| l.show()));
        then(60, Box::new(|_| press(0, "a")));
        then(250, Box::new(|l| l.hide()));
    }
    if cycles > 0 {
        then(500, Box::new(|_| println!("CYCLES DONE")));
    } else {
        then(0, Box::new(|l| l.show()));
        for c in flag("--type").unwrap_or_default().chars() {
            then(60, Box::new(move |_| press(0, &c.to_string())));
        }
        let down = flag("--down").and_then(|n| n.parse().ok()).unwrap_or(0);
        for i in 0..down {
            let first = if i == 0 { 400 } else { 30 };
            then(first, Box::new(|_| press(125, "\u{F701}")));
        }
        then(
            400,
            Box::new(|l| println!("READY visible={}", l.is_visible())),
        );
    }
    if let Some(seconds) = flag("--exit-after").and_then(|s| s.parse().ok()) {
        on_main_after(Duration::from_secs(seconds), || std::process::exit(0));
    }
    app.run();
}
