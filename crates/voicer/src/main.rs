//! Voicer: a small, calm audio recorder and editor with AI voice isolation.

mod app;
mod assets;
mod engine;
mod settings;
mod theme;
mod tools;
mod ui;

use gpui::{App, AppContext, Bounds, KeyBinding, QuitMode, TaskExt, WindowBounds, WindowOptions, actions, px, size};
use gpui_platform::application;

actions!(
    voicer,
    [
        PlayPause,
        ToggleRecord,
        Undo,
        Redo,
        Cut,
        Copy,
        Paste,
        Delete,
        TrimToSelection,
        SelectAll,
        Escape,
        ToggleLoop,
        IsolateVoice,
        Export,
        Import,
        ZoomIn,
        ZoomOut,
        ZoomFit,
        GoStart,
        GoEnd,
        OpenSettings,
        Quit,
    ]
);

/// Startup options for reproducible screenshots: `--demo` loads a synthetic take,
/// `--state <name>` opens a given screen.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub demo: bool,
    pub state: Option<String>,
    /// Audio files passed on the command line ("Abrir com Voicer").
    pub files: Vec<std::path::PathBuf>,
}

fn parse_args() -> Launch {
    let mut l = Launch::default();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--demo" => l.demo = true,
            "--state" => l.state = it.next(),
            f if !f.starts_with("--") => l.files.push(f.into()),
            _ => {}
        }
    }
    l
}

fn keymap(cx: &mut App) {
    // "Voicer && !TextField": plain-letter shortcuts must not fire while typing a name.
    let ctx = Some("Voicer && !TextField");
    cx.bind_keys([
        KeyBinding::new("space", PlayPause, ctx),
        KeyBinding::new("r", ToggleRecord, ctx),
        KeyBinding::new("ctrl-z", Undo, ctx),
        KeyBinding::new("ctrl-shift-z", Redo, ctx),
        KeyBinding::new("ctrl-y", Redo, ctx),
        KeyBinding::new("ctrl-x", Cut, ctx),
        KeyBinding::new("ctrl-c", Copy, ctx),
        KeyBinding::new("ctrl-v", Paste, ctx),
        KeyBinding::new("delete", Delete, ctx),
        KeyBinding::new("backspace", Delete, ctx),
        KeyBinding::new("ctrl-t", TrimToSelection, ctx),
        KeyBinding::new("ctrl-a", SelectAll, ctx),
        KeyBinding::new("escape", Escape, Some("Voicer")),
        KeyBinding::new("l", ToggleLoop, ctx),
        KeyBinding::new("ctrl-i", IsolateVoice, ctx),
        KeyBinding::new("ctrl-e", Export, ctx),
        KeyBinding::new("ctrl-o", Import, ctx),
        KeyBinding::new("=", ZoomIn, ctx),
        KeyBinding::new("+", ZoomIn, ctx),
        KeyBinding::new("ctrl-=", ZoomIn, ctx),
        KeyBinding::new("-", ZoomOut, ctx),
        KeyBinding::new("ctrl--", ZoomOut, ctx),
        KeyBinding::new("0", ZoomFit, ctx),
        KeyBinding::new("home", GoStart, ctx),
        KeyBinding::new("end", GoEnd, ctx),
        KeyBinding::new("ctrl-,", OpenSettings, ctx),
        KeyBinding::new("ctrl-q", Quit, None),
    ]);
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,voicer=info")).init();
    let launch = parse_args();
    application().with_assets(assets::Assets).with_quit_mode(QuitMode::LastWindowClosed).run(move |cx: &mut App| {
        assets::load_fonts(cx);
        keymap(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let launch = launch.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(960.0), px(600.0))),
                titlebar: Some(gpui::TitlebarOptions { title: Some("Voicer".into()), ..Default::default() }),
                app_id: Some("voicer".into()),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| app::VoicerApp::new(launch, window, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
