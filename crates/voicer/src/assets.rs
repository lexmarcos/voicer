//! Assets compiled into the binary: lucide icons (ISC) and the UI fonts (OFL).

use std::borrow::Cow;

use gpui::{App, AssetSource, SharedString};

macro_rules! embed {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_bytes!(concat!("../assets/", $name)) as &[u8])),*]
    };
}

static FILES: &[(&str, &[u8])] = embed!(
    "icons/arrow-down-up.svg",
    "icons/audio-lines.svg",
    "icons/check.svg",
    "icons/chevron-down.svg",
    "icons/clipboard-paste.svg",
    "icons/copy.svg",
    "icons/crop.svg",
    "icons/download.svg",
    "icons/eraser.svg",
    "icons/file-audio.svg",
    "icons/file-input.svg",
    "icons/file-output.svg",
    "icons/fold-horizontal.svg",
    "icons/folder-open.svg",
    "icons/gauge.svg",
    "icons/info.svg",
    "icons/loader-circle.svg",
    "icons/mic.svg",
    "icons/pause.svg",
    "icons/pencil.svg",
    "icons/play.svg",
    "icons/plus.svg",
    "icons/redo-2.svg",
    "icons/repeat.svg",
    "icons/scan.svg",
    "icons/scissors.svg",
    "icons/settings.svg",
    "icons/skip-back.svg",
    "icons/skip-forward.svg",
    "icons/sparkles.svg",
    "icons/square.svg",
    "icons/trash.svg",
    "icons/undo-2.svg",
    "icons/wand-sparkles.svg",
    "icons/x.svg",
    "icons/zoom-in.svg",
    "icons/zoom-out.svg",
);

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES.iter().find(|(p, _)| *p == path).map(|(_, b)| Cow::Borrowed(*b)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(FILES.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)).collect())
    }
}

pub fn load_fonts(cx: &App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf")),
    ];
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        log::error!("fonts: {e:#}");
    }
}

/// Icon names, so a typo is a compile error rather than a blank square.
#[allow(dead_code)] // the full embedded set, some kept for upcoming controls
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    ArrowDownUp,
    AudioLines,
    Check,
    ChevronDown,
    Paste,
    Copy,
    Crop,
    Download,
    Eraser,
    FileAudio,
    Import,
    Export,
    FoldHorizontal,
    FolderOpen,
    Gauge,
    Info,
    Loader,
    Mic,
    Pause,
    Pencil,
    Play,
    Plus,
    Redo,
    Repeat,
    ZoomFit,
    Scissors,
    Settings,
    SkipBack,
    SkipForward,
    Sparkles,
    Stop,
    Trash,
    Undo,
    Wand,
    X,
    ZoomIn,
    ZoomOut,
}

impl Icon {
    pub fn path(self) -> &'static str {
        match self {
            Icon::ArrowDownUp => "icons/arrow-down-up.svg",
            Icon::AudioLines => "icons/audio-lines.svg",
            Icon::Check => "icons/check.svg",
            Icon::ChevronDown => "icons/chevron-down.svg",
            Icon::Paste => "icons/clipboard-paste.svg",
            Icon::Copy => "icons/copy.svg",
            Icon::Crop => "icons/crop.svg",
            Icon::Download => "icons/download.svg",
            Icon::Eraser => "icons/eraser.svg",
            Icon::FileAudio => "icons/file-audio.svg",
            Icon::Import => "icons/file-input.svg",
            Icon::Export => "icons/file-output.svg",
            Icon::FoldHorizontal => "icons/fold-horizontal.svg",
            Icon::FolderOpen => "icons/folder-open.svg",
            Icon::Gauge => "icons/gauge.svg",
            Icon::Info => "icons/info.svg",
            Icon::Loader => "icons/loader-circle.svg",
            Icon::Mic => "icons/mic.svg",
            Icon::Pause => "icons/pause.svg",
            Icon::Pencil => "icons/pencil.svg",
            Icon::Play => "icons/play.svg",
            Icon::Plus => "icons/plus.svg",
            Icon::Redo => "icons/redo-2.svg",
            Icon::Repeat => "icons/repeat.svg",
            Icon::ZoomFit => "icons/scan.svg",
            Icon::Scissors => "icons/scissors.svg",
            Icon::Settings => "icons/settings.svg",
            Icon::SkipBack => "icons/skip-back.svg",
            Icon::SkipForward => "icons/skip-forward.svg",
            Icon::Sparkles => "icons/sparkles.svg",
            Icon::Stop => "icons/square.svg",
            Icon::Trash => "icons/trash.svg",
            Icon::Undo => "icons/undo-2.svg",
            Icon::Wand => "icons/wand-sparkles.svg",
            Icon::X => "icons/x.svg",
            Icon::ZoomIn => "icons/zoom-in.svg",
            Icon::ZoomOut => "icons/zoom-out.svg",
        }
    }
}
