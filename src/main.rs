//! Whiteboard: an always-on-top infinite board for text, images, videos and files.

mod board;
mod dictation_key;
mod geometry;
mod groups;
mod history;
mod native;
mod richtext;
mod sketch;
mod store;

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use futures::StreamExt as _;
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::prelude::*;
use gpui_kit::{
    ActivationPolicy, App, Bounds, Entity, KeyBinding, TitlebarOptions, WindowBounds, WindowKind,
    WindowOptions, point, px, size,
};

use crate::{
    board::{Board, PreviewItem, background_appearance},
    native::Event,
    store::{Document, Store},
};

gpui_kit::assets::icon_assets!(Icons, [File, Pin, RefreshCw]);

/// `WHITEBOARD_DIR` keeps test runs away from the real board.
fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("WHITEBOARD_DIR") {
        return Ok(dir.into());
    }
    let home = std::env::home_dir().context("no home folder")?;
    Ok(home.join("Library/Application Support/Whiteboard"))
}

/// Dropping the manager unregisters the shortcuts.
fn shortcuts() -> Result<GlobalHotKeyManager> {
    GlobalHotKeyEvent::set_event_handler(Some(|event: GlobalHotKeyEvent| {
        if event.state() == HotKeyState::Pressed {
            native::send(if event.id() == toggle_shortcut().id() {
                Event::ToggleWindow
            } else {
                Event::SendClipboard
            });
        }
    }));
    Ok(GlobalHotKeyManager::new()?)
}

fn clipboard_shortcut() -> HotKey {
    HotKey::new(Some(Modifiers::CONTROL | Modifiers::META), Code::KeyV)
}

/// What the F5 key types once [`dictation_key::remap`] changed it.
fn toggle_shortcut() -> HotKey {
    HotKey::new(None, Code::F18)
}

/// The key goes back to Dictation when the app quits.
fn use_dictation_key(shortcuts: &GlobalHotKeyManager, cx: &App) -> Result<()> {
    shortcuts.register(toggle_shortcut())?;
    // A test run must not change the keyboard, nor change it back under the real app.
    if std::env::var_os("WHITEBOARD_DIR").is_some() {
        return Ok(());
    }
    dictation_key::remap()?;
    cx.on_app_quit(|_| {
        if let Err(error) = dictation_key::restore() {
            eprintln!("whiteboard: cannot restore the Dictation key: {error:#}");
        }
        async {}
    })
    .detach();
    Ok(())
}

fn window_options(document: &Document, cx: &App) -> WindowOptions {
    let default = Bounds::centered(None, size(px(720.0), px(480.0)), cx);
    let bounds = document
        .settings
        .window
        .map(|r| Bounds::new(point(px(r.x), px(r.y)), size(px(r.w), px(r.h))))
        // A display may have been unplugged since the last launch.
        .filter(|bounds| cx.displays().iter().any(|d| d.bounds().intersects(bounds)))
        .unwrap_or(default);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            appears_transparent: true,
            ..Default::default()
        }),
        app_owns_titlebar_drag: true,
        kind: WindowKind::PopUp,
        is_resizable: true,
        window_min_size: Some(size(px(240.0), px(160.0))),
        window_background: background_appearance(document.settings),
        ..Default::default()
    }
}

fn start(cx: &mut App) -> Result<()> {
    gpui_kit::init(cx);
    Theme::change(ThemeMode::Dark, None, cx);
    // The window's root view paints this behind the board, which would hide what is behind the window.
    Theme::global_mut(cx).tokens.background = gpui_kit::transparent_black().into();
    cx.set_activation_policy(ActivationPolicy::Accessory);
    cx.bind_keys([KeyBinding::new("space", PreviewItem, Some("BoardFile"))]);

    let store = Store::open(data_dir()?)?;
    let document = store.load()?;
    let settings = document.settings;
    // Created before the window, so a Services request that launched the app is not lost.
    let mut events = native::events();
    let target = native::install_target(settings)?;
    let mut problems = Vec::new();
    let shortcuts = shortcuts()
        .inspect_err(|error| problems.push(format!("Shortcuts are not available: {error:#}")))
        .ok();
    if let Some(shortcuts) = &shortcuts {
        if let Err(error) = shortcuts.register(clipboard_shortcut()) {
            problems.push(format!("The ⌃⌘V shortcut is not available: {error:#}"));
        }
        if let Err(error) = use_dictation_key(shortcuts, cx) {
            problems.push(format!("The F5 key is not available: {error:#}"));
        }
    }

    let options = window_options(&document, cx);
    let window = gpui_kit::open_window(options, cx, move |window, cx| {
        let on_settings = move |settings| target.update_settings(settings);
        let board = cx.new(|cx| Board::new(store, document, on_settings, window, cx));
        board.update(cx, |board, cx| {
            if let Err(error) =
                native::ns_window(window).and_then(|w| native::set_up_window(&w, settings))
            {
                problems.push(format!("{error:#}"));
            }
            if !problems.is_empty() {
                board.show_notice(problems.join("\n"), cx);
            }
        });
        // Dropping the manager would unregister the shortcuts.
        std::mem::forget(shortcuts);
        board
    });
    cx.spawn(async move |cx| {
        let (window, board) = match window.await {
            Ok(opened) => opened,
            Err(error) => {
                eprintln!("whiteboard: cannot open the window: {error:#}");
                return cx.update(|cx| cx.quit());
            }
        };
        cx.update(|cx| connect(&board, cx));
        while let Some(event) = events.next().await {
            let handled = window.update(cx, |_, window, cx| {
                board.update(cx, |board, cx| board.handle_event(event, window, cx));
            });
            if handled.is_err() {
                break; // The window is gone: the app is quitting.
            }
        }
    })
    .detach();
    Ok(())
}

fn connect(board: &Entity<Board>, cx: &mut App) {
    let weak = board.downgrade();
    cx.intercept_keystrokes(move |event, window, cx| {
        let handled = weak
            .update(cx, |board, cx| {
                board.handle_key(&event.keystroke, window, cx)
            })
            .unwrap_or(false);
        if handled {
            cx.stop_propagation();
        }
    })
    .detach();
    let board = board.clone();
    cx.on_app_quit(move |cx| {
        if let Err(error) = board.read(cx).save() {
            eprintln!("whiteboard: {error:#}");
        }
        let promises = native::promises_folder();
        if promises.exists()
            && let Err(error) = std::fs::remove_dir_all(&promises)
        {
            eprintln!("whiteboard: cannot remove {}: {error}", promises.display());
        }
        async {}
    })
    .detach();
}

fn main() {
    let app = gpui_kit::application().with_assets(Icons);
    app.on_reopen(|_| native::send(Event::ShowWindow));
    app.run(|cx| {
        if let Err(error) = start(cx) {
            eprintln!("whiteboard: {error:#}");
            cx.quit();
        }
    });
}
