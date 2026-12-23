//! The board view: objects, gestures, keyboard and persistence.

use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::Result;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, Size as ControlSize,
    input::{TextDecoration, Textarea, TextareaState},
    native_menu::NativeMenu,
    tooltip::Tooltip,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, CursorStyle, Entity, FocusHandle, FontStyle, FontWeight, HighlightStyle,
    Keystroke, LineCap, LineJoin, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, PathStyle, PinchEvent, Pixels, Point, Rgba, ScrollEvent, SharedString,
    StrikethroughStyle, StrokeOptions, StyledText, Subscription, Task, TextRun, TextStyle,
    UnderlineStyle, Window, WindowBackgroundAppearance, WrappedLine, actions, canvas, div, img,
    point, px, rgb, rgba, svg,
};
use objc2::rc::Retained;

use crate::{
    geometry::{
        self, Camera, GAP, Rect, nearest_free, nearest_free_shift, place_at_center, place_below,
    },
    native::{self, Content, Event, Target},
    richtext::{RichText, Span, Style},
    sketch,
    store::{Document, Item, Kind, Settings, Store, now},
};

actions!(
    whiteboard,
    [
        CopyItem,
        PreviewItem,
        EditItem,
        RevealItem,
        DeleteItem,
        PasteHere,
        FitAll,
        Arrange
    ]
);

const FONT_SIZE: f32 = 14.0;
const LINE_HEIGHT: f32 = 20.0;
const TEXT_WIDTH: f32 = 360.0;
const TEXT_PADDING: (f32, f32) = (8.0, 6.0);
/// Room for the caret, and for rounding when the board is zoomed.
const TEXT_SLACK: f32 = 6.0;
const MIN_TEXT_WIDTH: f32 = 24.0;
const HIDDEN_EDITOR_OFFSET: f32 = 100_000.0;
const THUMBNAIL: (f32, f32) = (220.0, 160.0);
const MIN_FILE_WIDTH: f32 = 96.0;
const CAPTION_HEIGHT: f32 = 22.0;
const TOP_STRIP: f32 = 28.0;
const MARGIN: f32 = 40.0;
const UNDO_LIMIT: usize = 100;
/// How far the mouse moves before a press becomes a drag.
const DRAG_THRESHOLD: f32 = 4.0;
const GLIDE_TIME: Duration = Duration::from_millis(500);
const HIGHLIGHT_TIME: Duration = Duration::from_millis(1000);
/// The last part of `HIGHLIGHT_TIME`, when the highlight fades away.
const HIGHLIGHT_FADE: Duration = Duration::from_millis(300);

const TEXT_COLOR: u32 = 0xe8e8ea;
const MUTED_COLOR: u32 = 0x9a9aa2;
const ACCENT_COLOR: u32 = 0x6ea8fe;
/// Pastel red, for objects that were just added.
const NEW_COLOR: u32 = 0xff8f8f;
const BACKGROUND_COLOR: u32 = 0x17181b;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Placement {
    /// The middle of the window, or below what is there.
    Center,
    /// Right below the object added last, or in a free spot of the window.
    Below,
    /// Around a point of the window.
    At((f32, f32)),
}

struct Drag {
    /// The object under the pointer.
    id: u64,
    start: Point<Pixels>,
    /// Every object that moves along, and where it was.
    origins: Vec<(u64, Rect)>,
    moved: bool,
}

impl Drag {
    fn origin(&self, id: u64) -> Option<Rect> {
        self.origins.iter().find(|(i, _)| *i == id).map(|o| o.1)
    }
}

/// The rectangle drawn from an empty spot to select what it touches.
struct Marquee {
    /// In board coordinates, so it stays in place when the board scrolls.
    start: (f32, f32),
    /// In window coordinates, like the pointer.
    from: Point<Pixels>,
    to: Point<Pixels>,
    moved: bool,
}

/// The board sliding to `Document::camera`, like a trackpad swipe coming to rest.
struct Glide {
    from: Camera,
    /// Where the objects that move along came from.
    objects: HashMap<u64, Rect>,
    start: Instant,
}

/// An object to highlight once as just added.
struct Fresh {
    id: u64,
    /// When the user first saw it. None while the window is hidden or behind others.
    seen: Option<Instant>,
}

struct Imported {
    kind: Kind,
    size: (f32, f32),
}

pub struct Board {
    store: Store,
    document: Document,
    /// The camera on screen. Differs from the document's one only during a glide.
    shown: Camera,
    glide: Option<Glide>,
    /// How far the glide is, from 0 to 1.
    progress: f32,
    fresh: Vec<Fresh>,
    target: Retained<Target>,
    focus: FocusHandle,
    /// Edits the selected text, or takes the first key of a new one. It always has the focus,
    /// so that key goes through the input method like any other.
    editor: Entity<TextareaState>,
    selected: Option<u64>,
    /// Objects selected together. Empty while there is a `selected` one.
    group: Vec<u64>,
    marquee: Option<Marquee>,
    editing: bool,
    before_edit: Option<Vec<Item>>,
    /// The formatted states of the text during this edit.
    looks: Vec<RichText>,
    /// The last key was the editor's undo or redo, so its change may bring back a look.
    history_key: bool,
    hovered: Option<u64>,
    drag: Option<Drag>,
    undo: Vec<Vec<Item>>,
    redo: Vec<Vec<Item>>,
    importing: usize,
    /// Quit as soon as the running imports are done.
    quitting: bool,
    /// Dropped files that other apps are still writing. Below zero for a moment when one
    /// arrives before the count does.
    promised: isize,
    notice: Option<SharedString>,
    notice_task: Option<Task<()>>,
    save_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Board {
    pub fn new(
        store: Store,
        document: Document,
        target: Retained<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 100_000));
        let focus = cx.focus_handle();
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        let subscriptions = vec![
            cx.observe_in(&editor, window, |board, _, window, cx| {
                board.editor_changed(window, cx)
            }),
            cx.observe_window_bounds(window, |board, window, cx| {
                let bounds = window.window_bounds().get_bounds();
                board.document.settings.window = Some(Rect::new(
                    bounds.origin.x.into(),
                    bounds.origin.y.into(),
                    bounds.size.width.into(),
                    bounds.size.height.into(),
                ));
                board.schedule_save(cx);
            }),
            // Objects added in the meantime are highlighted now.
            cx.observe_window_activation(window, |_, _, cx| cx.notify()),
        ];
        Self {
            store,
            shown: document.camera,
            glide: None,
            progress: 1.0,
            fresh: Vec::new(),
            document,
            target,
            focus,
            editor,
            selected: None,
            group: Vec::new(),
            marquee: None,
            editing: false,
            before_edit: None,
            looks: Vec::new(),
            history_key: false,
            hovered: None,
            drag: None,
            undo: Vec::new(),
            redo: Vec::new(),
            importing: 0,
            quitting: false,
            promised: 0,
            notice: None,
            notice_task: None,
            save_task: None,
            _subscriptions: subscriptions,
        }
    }

    // MARK: State

    fn item(&self, id: u64) -> Option<&Item> {
        self.document.items.iter().find(|item| item.id == id)
    }

    fn item_mut(&mut self, id: u64) -> Option<&mut Item> {
        self.document.items.iter_mut().find(|item| item.id == id)
    }

    fn selected_item(&self) -> Option<&Item> {
        self.item(self.selected?)
    }

    fn rects_except(&self, id: Option<u64>) -> Vec<Rect> {
        self.document
            .items
            .iter()
            .filter(|item| Some(item.id) != id)
            .map(|item| item.rect)
            .collect()
    }

    fn file_path(&self, item: &Item) -> Option<PathBuf> {
        match &item.kind {
            Kind::File { folder, name, .. } => Some(self.store.file(folder, name)),
            Kind::Text { .. } => None,
        }
    }

    fn checkpoint(&mut self, items: Vec<Item>) {
        self.undo.push(items);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// The objects as they were before the edit or drag in progress.
    fn settled_items(&self) -> Vec<Item> {
        let mut items = self
            .before_edit
            .as_ref()
            .unwrap_or(&self.document.items)
            .clone();
        if let Some(drag) = &self.drag {
            restore(&mut items, drag);
        }
        items
    }

    /// Cancels a drag, so that its unfinished positions are not kept.
    fn cancel_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            restore(&mut self.document.items, &drag);
        }
    }

    fn step_history(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_drag();
        let (from, to) = if back {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let Some(items) = from.pop() else { return };
        to.push(std::mem::replace(&mut self.document.items, items));
        self.select(None, window, cx);
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.schedule_save(cx);
        cx.notify();
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_task = Some(cx.spawn(async move |board, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            // The board is gone only when the app is quitting, which saves by itself.
            let _ = board.update(cx, |board, cx| {
                if let Err(error) = board.save() {
                    board.show_notice(format!("{error:#}"), cx);
                }
            });
        }));
    }

    pub fn save(&self) -> Result<()> {
        let Some(drag) = &self.drag else {
            return self.store.save(&self.document);
        };
        let mut document = self.document.clone();
        restore(&mut document.items, drag);
        self.store.save(&document)
    }

    pub fn show_notice(&mut self, text: String, cx: &mut Context<Self>) {
        eprintln!("whiteboard: {text}");
        self.notice = Some(text.into());
        self.notice_task = Some(cx.spawn(async move |board, cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            let _ = board.update(cx, |board, cx| {
                board.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    // MARK: Native events

    pub fn handle_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.document.settings;
        match event {
            Event::Drop(contents, position) => {
                self.add(contents, Placement::At(position), window, cx);
            }
            Event::PromisesStarted(count) => self.promised += count as isize,
            Event::PromiseEnded => {
                self.promised -= 1;
                self.quit_when_ready(window, cx);
            }
            Event::Send(contents) => self.add(contents, Placement::Below, window, cx),
            Event::SendClipboard => self.add(native::clipboard(), Placement::Below, window, cx),
            Event::FitAll => self.fit(window, cx),
            Event::Arrange => self.arrange(window, cx),
            Event::ToggleWindow => {
                self.with_window(window, cx, move |w| native::toggle(w, settings.pinned));
            }
            Event::ShowWindow => self.with_window(window, cx, native::show),
            Event::TogglePin => self.toggle_pin(window, cx),
            Event::SetOpacity(opacity) => {
                self.document.settings.opacity = opacity;
                self.settings_changed(cx);
            }
            Event::ToggleBlur => {
                self.document.settings.blur = !settings.blur;
                window.set_background_appearance(background_appearance(self.document.settings));
                self.settings_changed(cx);
            }
            Event::Failed(message) => self.show_notice(message, cx),
            Event::Quit => self.quit(window, cx),
        }
    }

    /// Waits for files being copied, which would be lost. Asking again quits at once.
    fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_edit(window, cx);
        if !self.has_pending_files() || self.quitting {
            return cx.quit();
        }
        self.quitting = true;
        self.show_notice(
            "Quitting once the files are added. Quit again to stop now.".into(),
            cx,
        );
    }

    fn has_pending_files(&self) -> bool {
        self.importing > 0 || self.promised > 0
    }

    fn quit_when_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quitting && !self.has_pending_files() {
            self.quit(window, cx);
        }
    }

    fn with_window(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&objc2_app_kit::NSWindow) + 'static,
    ) {
        match native::ns_window(window) {
            // AppKit calls back into GPUI while the window changes, so wait for this update.
            Ok(native) => cx.spawn(async move |_, _| run(&native)).detach(),
            Err(error) => self.show_notice(format!("{error:#}"), cx),
        }
    }

    fn toggle_pin(&mut self, window: &Window, cx: &mut Context<Self>) {
        let pinned = !self.document.settings.pinned;
        self.document.settings.pinned = pinned;
        self.with_window(window, cx, move |w| native::set_pinned(w, pinned));
        self.settings_changed(cx);
    }

    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        self.target.update_settings(self.document.settings);
        self.changed(cx);
    }

    // MARK: Camera

    fn glide_to(&mut self, camera: Camera, cx: &mut Context<Self>) {
        self.glide_with(HashMap::new(), camera, cx);
    }

    /// Glides to `camera` while objects move from the given rects to their own.
    fn glide_with(
        &mut self,
        mut objects: HashMap<u64, Rect>,
        camera: Camera,
        cx: &mut Context<Self>,
    ) {
        // Objects still on the move go on from where they are.
        if let Some(glide) = self.glide.take() {
            for item in &self.document.items {
                if let Some(from) = glide.objects.get(&item.id) {
                    let to = objects.get(&item.id).copied().unwrap_or(item.rect);
                    objects.insert(item.id, from.towards(to, self.progress));
                }
            }
        }
        // A selection rectangle has to stay under the pointer, so nothing glides then.
        let moves = self.marquee.is_none() && (camera != self.shown || !objects.is_empty());
        self.glide = (moves && !native::reduce_motion()).then(|| Glide {
            from: self.shown,
            objects,
            start: Instant::now(),
        });
        self.document.camera = camera;
        self.update_marquee(cx);
        self.changed(cx);
    }

    /// Moves the glide on by one frame.
    fn step_glide(&mut self, window: &Window) {
        self.shown = self.document.camera;
        let Some(glide) = &self.glide else { return };
        let t = glide.start.elapsed().as_secs_f32() / GLIDE_TIME.as_secs_f32();
        if t >= 1.0 {
            self.glide = None;
            return;
        }
        let eased = 1.0 - (1.0 - t).powi(3);
        self.shown = glide.from.towards(self.document.camera, eased);
        self.progress = eased;
        window.request_animation_frame();
    }

    /// Starts the highlights the user can see now, and ends those that are over.
    fn step_highlights(&mut self, window: &Window) {
        if self.fresh.is_empty() {
            return;
        }
        // During a glide the object may still be outside the window.
        if self.glide.is_none() {
            let pinned = self.document.settings.pinned;
            // Without the native window, highlight now rather than never.
            if native::ns_window(window).map_or(true, |w| native::is_seen(&w, pinned)) {
                for fresh in &mut self.fresh {
                    fresh.seen.get_or_insert_with(Instant::now);
                }
            }
        }
        self.fresh
            .retain(|fresh| fresh.seen.is_none_or(|at| at.elapsed() < HIGHLIGHT_TIME));
        if self.fresh.iter().any(|fresh| fresh.seen.is_some()) {
            window.request_animation_frame();
        }
    }

    /// How strong the highlight of an object is, from 0 to 1.
    fn highlight(&self, id: u64) -> Option<f32> {
        let seen = self.fresh.iter().find(|fresh| fresh.id == id)?.seen?;
        let left = HIGHLIGHT_TIME.saturating_sub(seen.elapsed());
        Some((left.as_secs_f32() / HIGHLIGHT_FADE.as_secs_f32()).min(1.0))
    }

    /// The user takes over: the board stays where it is on screen.
    fn stop_glide(&mut self) {
        // Objects on the move go to their places at once, and the board with them.
        if self
            .glide
            .take()
            .is_some_and(|glide| glide.objects.is_empty())
        {
            self.document.camera = self.shown;
        }
    }

    /// Where an object is in the window right now.
    fn rect_on_screen(&self, item: &Item) -> Rect {
        let from = self.glide.as_ref().and_then(|g| g.objects.get(&item.id));
        let rect = from.map_or(item.rect, |from| from.towards(item.rect, self.progress));
        self.shown.to_screen(rect)
    }

    // MARK: Adding

    fn add(
        &mut self,
        contents: Vec<Content>,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if contents.is_empty() {
            return self.show_notice("There is nothing to add".into(), cx);
        }
        self.finish_edit(window, cx);
        let mut next = placement;
        let mut files = Vec::new();
        for content in contents {
            match content {
                Content::Text(text) => {
                    let RichText { text, spans } = text.trimmed();
                    let size = measure(&text, &spans, window, cx);
                    self.insert(
                        Imported {
                            kind: Kind::Text { text, spans },
                            size,
                        },
                        next,
                        window,
                        cx,
                    );
                    next = Placement::Below;
                }
                file => files.push(file),
            }
        }
        if files.is_empty() {
            return;
        }
        // Large files take a while to copy, so each one shows up when it is ready.
        self.importing += files.len();
        cx.notify();
        let store = self.store.clone();
        cx.spawn_in(window, async move |board, cx| {
            for file in files {
                let store = store.clone();
                let imported = cx
                    .background_spawn(async move { import(&store, file).await })
                    .await;
                // Fails only when the window is gone, and then there is nothing to update.
                let _ = board.update_in(cx, |board, window, cx| {
                    board.importing -= 1;
                    match imported {
                        Ok(imported) => {
                            board.insert(imported, next, window, cx);
                            next = Placement::Below;
                        }
                        Err(error) => board.show_notice(format!("{error:#}"), cx),
                    }
                    board.quit_when_ready(window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn insert(
        &mut self,
        Imported { kind, size }: Imported,
        placement: Placement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        if matches!(placement, Placement::At(_)) {
            // The point is where the user sees it now, not where the board is going.
            self.stop_glide();
        }
        let viewport = viewport(window);
        let area = free_area(viewport);
        let view = self.document.camera.view(area);
        let before = self.settled_items();
        let mut others = self.rects_except(None);
        // Undoing the edit or drag in progress must not put an object on top of this one.
        others.extend(before.iter().map(|item| item.rect));
        let center = self
            .document
            .camera
            .to_board((viewport.0 / 2.0, (viewport.1 + TOP_STRIP) / 2.0));
        // Ids only grow, so the highest one is the object added last.
        let last = self
            .document
            .items
            .iter()
            .max_by_key(|item| item.id)
            .map(|item| item.rect);
        let rect = match (placement, last) {
            (Placement::At(position), _) => {
                let position = self.document.camera.to_board(position);
                nearest_free(Rect::centered(position, size), &others)
            }
            (Placement::Below, Some(last)) => place_below(&last, size, &others, &view),
            _ => place_at_center(center, size, &others),
        };
        self.checkpoint(before);
        let id = self.document.next_id();
        let item = Item {
            id,
            kind,
            rect,
            added_at: now(),
        };
        if let Some(before) = &mut self.before_edit {
            // Undoing the edit in progress must not take this object away.
            before.push(item.clone());
        }
        self.document.items.push(item);
        // An undone object may have had the same id.
        self.fresh.retain(|fresh| fresh.id != id);
        self.fresh.push(Fresh { id, seen: None });
        let mut camera = self.document.camera;
        if matches!(placement, Placement::At(_)) {
            camera.reveal(rect, viewport, MARGIN);
        } else if !view.contains(&rect) {
            camera.center_on(rect, area);
        }
        // Moving the board during a drag would pull it away from the pointer.
        let dragging = self.drag.is_some() || self.marquee.is_some();
        if !dragging && camera != self.document.camera {
            self.glide_to(camera, cx);
        }
        self.changed(cx);
        id
    }

    /// Adds what is on the clipboard, or types it when a text is being edited.
    fn paste(&mut self, formatted: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut contents = if formatted {
            native::clipboard()
        } else {
            native::clipboard_unformatted()
        };
        if self.editing
            && let [Content::Text(text)] = contents.as_mut_slice()
        {
            return self.insert_text(std::mem::take(text), formatted, window, cx);
        }
        // Blank text makes no object, but it can be typed.
        if self.editing
            && contents.is_empty()
            && let Some(text) = native::clipboard_text()
        {
            return self.insert_text(RichText::plain(&text), false, window, cx);
        }
        self.add(contents, Placement::Center, window, cx);
    }

    fn insert_text(
        &mut self,
        text: RichText,
        formatted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.editor.read(cx).selected_range();
        self.editor.update(cx, |editor, cx| {
            editor.replace(text.text.clone(), window, cx)
        });
        let value = self.editor.read(cx).value().to_string();
        let Some(id) = self.selected else { return };
        let Some(mut edited) = self.item(id).and_then(rich_text) else {
            return;
        };
        self.remember_look(&edited);
        if formatted {
            edited.insert(range, &text);
        } else {
            // It takes the look of the text around it, as if it was typed.
            edited.edit(value.clone());
        }
        if edited.text == value {
            self.set_text(id, edited, window, cx);
        }
    }

    // MARK: Selecting and editing

    fn select(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_edit(window, cx);
        self.group.clear();
        self.marquee = None;
        self.selected = id.filter(|id| self.item(*id).is_some());
        match self.selected_item().map(|item| item.kind.clone()) {
            Some(Kind::Text { text, spans }) => {
                let end = text.len();
                let look = decorations(&spans);
                self.editor.update(cx, |editor, cx| {
                    editor.set_value(text, window, cx);
                    editor.set_decorations(look, cx);
                    editor.set_selected_range(end..end, cx);
                    editor.focus(window, cx);
                });
            }
            _ => self.clear_editor(window, cx),
        }
        cx.notify();
    }

    /// Makes the editor ready for a new text. Anything left in it would become one.
    fn clear_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            if !editor.value().is_empty() {
                editor.set_value("", window, cx);
            }
            editor.focus(window, cx);
        });
    }

    /// Selects several objects. A single one is selected as if it was clicked.
    fn select_all(&mut self, ids: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) {
        if let [id] = ids[..] {
            return self.select(Some(id), window, cx);
        }
        self.select(None, window, cx);
        self.group = ids;
    }

    fn begin_edit(&mut self, caret: Option<usize>, cx: &mut Context<Self>) {
        if !self.editing {
            self.editing = true;
            self.before_edit = Some(self.document.items.clone());
            self.looks.clear();
        }
        if let Some(caret) = caret {
            self.editor
                .update(cx, |editor, cx| editor.set_selected_range(caret..caret, cx));
        }
        cx.notify();
    }

    /// Runs on every change in the editor, including unfinished input method text.
    fn editor_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (value, composing) = {
            let editor = self.editor.read(cx);
            (editor.value().to_string(), editor.is_composing())
        };
        let selected = self.selected_item();
        let Some((id, mut text)) = selected.and_then(|item| Some((item.id, rich_text(item)?)))
        else {
            return self.typed(value, composing, window, cx);
        };
        if text.text == value && !composing {
            return;
        }
        self.begin_edit(None, cx);
        self.remember_look(&text);
        let mut looks = self.looks.iter();
        match looks.rfind(|look| self.history_key && look.text == value) {
            Some(look) => text = look.clone(),
            None => text.edit(value),
        }
        self.set_text(id, text, window, cx);
    }

    /// Starts a new text with what was typed while no text was selected.
    fn typed(
        &mut self,
        value: String,
        composing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if value.trim().is_empty() {
            if !value.is_empty() && !composing {
                self.clear_editor(window, cx);
                // An input method takes the space before the key binding sees it.
                if value == " " {
                    self.preview(window, cx);
                }
            }
            return;
        }
        self.cancel_drag();
        self.marquee = None;
        self.group.clear();
        let before = self.document.items.clone();
        let viewport = viewport(window);
        let area = free_area(viewport);
        let mut camera = self.document.camera;
        let center = camera.to_board((viewport.0 / 2.0, (viewport.1 + TOP_STRIP) / 2.0));
        let size = measure(&value, &[], window, cx);
        let rect = place_at_center(center, size, &self.rects_except(None));
        let id = self.push_text(rect);
        // Not through `select`: setting the editor's text would end the input method's word.
        self.selected = Some(id);
        self.editing = true;
        self.before_edit = Some(before);
        self.looks.clear();
        self.set_text(id, RichText::plain(&value), window, cx);
        if !camera.view(area).contains(&rect) {
            camera.center_on(rect, area);
            self.glide_to(camera, cx);
        }
    }

    /// Adds an empty text object.
    fn push_text(&mut self, rect: Rect) -> u64 {
        let id = self.document.next_id();
        self.document.items.push(Item {
            id,
            kind: Kind::Text {
                text: String::new(),
                spans: Vec::new(),
            },
            rect,
            added_at: now(),
        });
        id
    }

    /// The editor's undo knows only the text, so the formatting it had is kept here.
    fn remember_look(&mut self, text: &RichText) {
        if !text.spans.is_empty() && !self.looks.contains(text) {
            self.looks.push(text.clone());
            if self.looks.len() > UNDO_LIMIT {
                self.looks.remove(0);
            }
        }
    }

    fn set_text(
        &mut self,
        id: u64,
        RichText { text, spans }: RichText,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let size = measure(&text, &spans, window, cx);
        self.editor.update(cx, |editor, cx| {
            editor.set_decorations(decorations(&spans), cx)
        });
        if let Some(item) = self.item_mut(id) {
            item.kind = Kind::Text { text, spans };
            (item.rect.w, item.rect.h) = size;
        }
        self.changed(cx);
    }

    /// Drops the blank lines and spaces left around a typed text.
    fn trim(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.item(id).and_then(rich_text) else {
            return;
        };
        let trimmed = text.clone().trimmed();
        if trimmed == text {
            return;
        }
        // The editor must follow, or its old text would come back with the next key.
        self.editor.update(cx, |editor, cx| {
            editor.set_value(trimmed.text.clone(), window, cx)
        });
        self.set_text(id, trimmed, window, cx);
    }

    fn finish_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.editing) {
            return;
        }
        let before = self.before_edit.take().unwrap_or_default();
        let Some(id) = self.selected else { return };
        self.trim(id, window, cx);
        let others = self.rects_except(Some(id));
        if let Some(item) = self.item_mut(id) {
            if matches!(&item.kind, Kind::Text { text, .. } if text.trim().is_empty()) {
                self.document.items.retain(|item| item.id != id);
                self.selected = None;
            } else {
                // The text may have grown into a neighbour.
                item.rect = nearest_free(item.rect, &others);
            }
        }
        if before != self.document.items {
            self.checkpoint(before);
        }
        if self.selected.is_none() {
            self.clear_editor(window, cx);
        }
        self.changed(cx);
    }

    fn new_text(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_edit(window, cx);
        let before = self.document.items.clone();
        let (x, y) = self.document.camera.to_board((at.x.into(), at.y.into()));
        let (w, h) = measure("", &[], window, cx);
        let rect = nearest_free(Rect::new(x, y - h / 2.0, w, h), &self.rects_except(None));
        let id = self.push_text(rect);
        self.select(Some(id), window, cx);
        self.editing = true;
        self.before_edit = Some(before);
        self.looks.clear();
        self.changed(cx);
    }

    // MARK: Commands

    /// Returns false when nothing was copied.
    fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.group.is_empty() {
            self.show_notice("Only one object can be copied at a time".into(), cx);
            return false;
        }
        let Some(item) = self.selected_item() else {
            return false;
        };
        let result = match &item.kind {
            Kind::Text { text, spans } => native::copy_text(&RichText {
                text: text.clone(),
                spans: spans.clone(),
            }),
            Kind::File { folder, name, .. } => native::copy_file(&self.store.file(folder, name)),
        };
        if let Err(error) = &result {
            self.show_notice(format!("{error:#}"), cx);
        }
        result.is_ok()
    }

    fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.selected_item().and_then(|item| self.file_path(item)) {
            if window.can_preview_files() {
                window.preview_file(&path, &PreviewItem);
            } else {
                self.show_notice("Preview is not available".into(), cx);
            }
        }
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_edit(window, cx);
        self.cancel_drag();
        let mut ids = std::mem::take(&mut self.group);
        ids.extend(self.selected);
        if ids.is_empty() {
            return;
        }
        self.checkpoint(self.document.items.clone());
        self.document.items.retain(|item| !ids.contains(&item.id));
        self.select(None, window, cx);
        self.changed(cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select(None, window, cx);
        self.cancel_drag();
        if self.document.items.is_empty() {
            return;
        }
        let items = std::mem::take(&mut self.document.items);
        self.checkpoint(items);
        self.glide = None;
        self.document.camera = Camera::default();
        self.changed(cx);
    }

    fn fit(&mut self, window: &Window, cx: &mut Context<Self>) {
        let camera = self.fit_camera(window);
        self.glide_to(camera, cx);
    }

    /// Packs the objects into a block shaped like the window and shows them all.
    fn arrange(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_item(window, cx);
        if self.editing {
            self.select(self.selected, window, cx);
        }
        let before = self.document.items.clone();
        if let Some(bounds) = self.rects_except(None).into_iter().reduce(Rect::union) {
            let (width, height) = viewport(window);
            let area = (width - 2.0 * MARGIN, height - TOP_STRIP - 2.0 * MARGIN);
            let sizes: Vec<_> = before.iter().map(|i| (i.rect.w, i.rect.h)).collect();
            let corners = geometry::arrange(&sizes, (area.0.max(1.0), area.1.max(1.0)));
            for (item, (x, y)) in self.document.items.iter_mut().zip(corners) {
                item.rect = item.rect.at(bounds.x + x, bounds.y + y);
            }
        }
        let mut moved = HashMap::new();
        if before != self.document.items {
            moved.extend(before.iter().map(|item| (item.id, item.rect)));
            self.checkpoint(before);
        }
        let camera = self.fit_camera(window);
        self.glide_with(moved, camera, cx);
    }

    fn fit_camera(&self, window: &Window) -> Camera {
        let (width, height) = viewport(window);
        let mut camera = Camera::fit(
            &self.rects_except(None),
            (width, height - TOP_STRIP),
            MARGIN,
        );
        camera.pan.1 += TOP_STRIP;
        camera
    }

    fn zoom(&mut self, anchor: (f32, f32), factor: f32, cx: &mut Context<Self>) {
        self.stop_glide();
        self.document.camera.zoom_at(anchor, factor);
        self.update_marquee(cx);
        self.changed(cx);
    }

    /// Handles a key before the editor sees it. Returns false to let it through.
    pub fn handle_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = key.modifiers;
        let command = modifiers.platform && !modifiers.control && !modifiers.alt;
        let plain = !modifiers.modified();
        let name = key.key.as_str();
        // Keys that work in every state.
        match name {
            "q" if command => {
                self.quit(window, cx);
                return true;
            }
            "w" if command => {
                self.finish_edit(window, cx);
                self.with_window(window, cx, |w| w.orderOut(None));
                return true;
            }
            "0" if command => {
                self.fit(window, cx);
                return true;
            }
            "=" | "+" | "-" if command => {
                let (width, height) = viewport(window);
                let factor = if name == "-" { 0.8 } else { 1.25 };
                self.zoom((width / 2.0, height / 2.0), factor, cx);
                return true;
            }
            _ => {}
        }
        self.history_key = name == "z" && command;
        if self.editing {
            if self.editor.read(cx).is_composing() {
                return false;
            }
            return match name {
                "escape" if plain => {
                    self.select(None, window, cx);
                    true
                }
                "enter" if command => {
                    self.finish_edit(window, cx);
                    self.select(self.selected, window, cx);
                    true
                }
                "v" if command => {
                    self.paste(!modifiers.shift, window, cx);
                    true
                }
                _ => false,
            };
        }
        let text_selected = matches!(
            self.selected_item(),
            Some(Item {
                kind: Kind::Text { .. },
                ..
            })
        );
        match name {
            "c" if command => {
                self.copy(cx);
            }
            "x" if command => {
                if self.copy(cx) {
                    self.delete(window, cx);
                }
            }
            "v" if command => self.paste(!modifiers.shift, window, cx),
            "z" if command => self.step_history(!modifiers.shift, window, cx),
            "a" if command && modifiers.shift => self.arrange(window, cx),
            "a" if command => {
                let ids = self.document.items.iter().map(|item| item.id).collect();
                self.select_all(ids, window, cx);
            }
            "backspace" | "delete" if plain => self.delete(window, cx),
            "escape" if plain && (self.selected.is_some() || !self.group.is_empty()) => {
                self.select(None, window, cx)
            }
            "escape" if plain => self.with_window(window, cx, |w| w.orderOut(None)),
            "enter" if plain && text_selected => self.begin_edit(None, cx),
            "enter" if plain => self.preview(window, cx),
            "left" | "right" | "up" | "down" | "home" | "end" if text_selected => {
                self.begin_edit(None, cx);
                return false;
            }
            _ => return false,
        }
        true
    }

    // MARK: Mouse

    fn item_mouse_down(
        &mut self,
        id: u64,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let grouped = self.group.contains(&id) && event.click_count == 1;
        if !grouped && (self.selected != Some(id) || self.editing) {
            self.select(Some(id), window, cx);
        }
        let Some(item) = self.item(id) else { return };
        let rect = item.rect;
        if event.click_count == 2 {
            match &item.kind {
                Kind::Text { text, spans } => {
                    let (x, y) = self
                        .document
                        .camera
                        .to_board((event.position.x.into(), event.position.y.into()));
                    let inside = (x - rect.x - TEXT_PADDING.0, y - rect.y - TEXT_PADDING.1);
                    let caret = index_at(text, spans, inside, window, cx);
                    self.begin_edit(Some(caret), cx);
                }
                Kind::File { .. } => self.preview(window, cx),
            }
            self.drag = None;
            return;
        }
        self.drag = Some(Drag {
            id,
            start: event.position,
            origins: self
                .document
                .items
                .iter()
                .filter(|item| item.id == id || (grouped && self.group.contains(&item.id)))
                .map(|item| (item.id, item.rect))
                .collect(),
            moved: false,
        });
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.marquee.is_some() {
            return self.move_marquee(event, window, cx);
        }
        let zoom = self.document.camera.zoom;
        let Some(drag) = &mut self.drag else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released outside the window.
            return self.drop_item(window, cx);
        }
        let delta = event.position - drag.start;
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if !drag.moved && dx.hypot(dy) < DRAG_THRESHOLD {
            return;
        }
        drag.moved = true;
        for item in &mut self.document.items {
            if let Some(origin) = drag.origin(item.id) {
                item.rect = item.rect.at(origin.x + dx / zoom, origin.y + dy / zoom);
            }
        }
        cx.notify();
    }

    fn start_marquee(&mut self, at: Point<Pixels>) {
        self.marquee = Some(Marquee {
            start: self.document.camera.to_board((at.x.into(), at.y.into())),
            from: at,
            to: at,
            moved: false,
        });
    }

    fn move_marquee(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released outside the window.
            return self.finish_marquee(window, cx);
        }
        let Some(marquee) = &mut self.marquee else {
            return;
        };
        marquee.to = event.position;
        let delta = event.position - marquee.from;
        marquee.moved |= f32::from(delta.x).hypot(f32::from(delta.y)) >= DRAG_THRESHOLD;
        self.update_marquee(cx);
    }

    /// Selects what the rectangle touches now.
    fn update_marquee(&mut self, cx: &mut Context<Self>) {
        if let Some(area) = self.marquee_rect() {
            let items = self.document.items.iter();
            self.group = items
                .filter(|item| item.rect.intersects(&area))
                .map(|item| item.id)
                .collect();
            cx.notify();
        }
    }

    /// In board coordinates. None until the pointer has really moved.
    fn marquee_rect(&self) -> Option<Rect> {
        let marquee = self.marquee.as_ref().filter(|marquee| marquee.moved)?;
        let to = (marquee.to.x.into(), marquee.to.y.into());
        let (x, y) = self.document.camera.to_board(to);
        let corner = |(x, y): (f32, f32)| Rect::new(x, y, 0.0, 0.0);
        Some(corner(marquee.start).union(corner((x, y))))
    }

    fn finish_marquee(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The objects may have changed since the pointer last moved.
        self.update_marquee(cx);
        if self.marquee.take().is_some_and(|marquee| marquee.moved) {
            let ids = std::mem::take(&mut self.group);
            self.select_all(ids, window, cx);
        }
    }

    fn mouse_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_marquee(window, cx);
        self.drop_item(window, cx);
    }

    fn drop_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        if !drag.moved {
            // A plain click on one of several selected objects selects just that one.
            if self.group.contains(&drag.id) {
                self.select(Some(drag.id), window, cx);
            }
            return;
        }
        let mut before = self.document.items.clone();
        restore(&mut before, &drag);
        let (moving, others): (Vec<&Item>, Vec<&Item>) = self
            .document
            .items
            .iter()
            .partition(|item| drag.origin(item.id).is_some());
        let rects = |items: Vec<&Item>| items.iter().map(|item| item.rect).collect::<Vec<_>>();
        let (dx, dy) = nearest_free_shift(&rects(moving), &rects(others));
        for item in &mut self.document.items {
            if drag.origin(item.id).is_some() {
                item.rect = item.rect.at(item.rect.x + dx, item.rect.y + dy);
            }
        }
        if before != self.document.items {
            self.checkpoint(before);
        }
        self.changed(cx);
    }

    fn scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(LINE_HEIGHT));
        if event.modifiers.platform {
            let anchor = (event.position.x.into(), event.position.y.into());
            return self.zoom(anchor, (f32::from(delta.y) * 0.005).exp(), cx);
        }
        self.stop_glide();
        self.document.camera.pan.0 += f32::from(delta.x);
        self.document.camera.pan.1 += f32::from(delta.y);
        self.update_marquee(cx);
        self.changed(cx);
    }

    fn item_menu(
        &mut self,
        id: u64,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.group.contains(&id) {
            return NativeMenu::new()
                .menu(
                    format!("Delete {} Objects", self.group.len()),
                    Box::new(DeleteItem),
                )
                .show(position, window, cx);
        }
        self.select(Some(id), window, cx);
        let menu = NativeMenu::new().menu("Copy", Box::new(CopyItem));
        let menu = match self.selected_item().map(|item| &item.kind) {
            Some(Kind::Text { .. }) => menu.menu("Edit", Box::new(EditItem)),
            Some(Kind::File { .. }) => menu
                .menu("Preview", Box::new(PreviewItem))
                .menu("Show in Finder", Box::new(RevealItem)),
            None => return,
        };
        menu.separator()
            .menu("Delete", Box::new(DeleteItem))
            .show(position, window, cx);
    }

    // MARK: Rendering

    fn render_item(&self, item: &Item, cx: &mut Context<Self>) -> impl IntoElement {
        let id = item.id;
        let zoom = self.shown.zoom;
        let rect = self.rect_on_screen(item);
        let selected = self.selected == Some(id);
        let grouped = self.group.contains(&id);
        let editing = selected && self.editing;
        let dragging = self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.moved && drag.origin(id).is_some());

        let content = match &item.kind {
            Kind::Text { text, spans } => self.render_text(text, spans, zoom, selected, editing),
            Kind::File {
                folder,
                name,
                thumbnail,
            } => {
                let height = (item.rect.h - CAPTION_HEIGHT) * zoom;
                let picture = div()
                    .flex()
                    .justify_center()
                    .items_center()
                    .w_full()
                    .h(px(height));
                div()
                    .size_full()
                    .child(if *thumbnail {
                        picture.child(
                            img(self.store.thumbnail(folder))
                                .max_w_full()
                                .max_h_full()
                                .rounded(px(4.0 * zoom))
                                // Keeps dark pictures visible on the dark board.
                                .border_1()
                                .border_color(rgba(0xffffff24)),
                        )
                    } else {
                        picture.child(
                            svg()
                                .path("icons/file.svg")
                                .size(px(40.0 * zoom))
                                .text_color(rgb(MUTED_COLOR)),
                        )
                    })
                    .child(
                        div()
                            .h(px(CAPTION_HEIGHT * zoom))
                            .line_height(px(CAPTION_HEIGHT * zoom))
                            .text_size(px(11.0 * zoom))
                            .text_color(rgb(MUTED_COLOR))
                            .text_center()
                            .truncate()
                            .child(name.clone()),
                    )
                    .into_any_element()
            }
        };

        div()
            .id(("item", id))
            .absolute()
            .left(px(rect.x))
            .top(px(rect.y))
            .w(px(rect.w))
            .h(px(rect.h))
            .rounded(px(4.0))
            .border_1()
            .border_color(rgba(0x00000000))
            .when(self.hovered == Some(id) || dragging, |this| {
                this.border_dashed().border_color(rgb(MUTED_COLOR))
            })
            .when(selected || grouped, |this| {
                this.border_color(rgb(ACCENT_COLOR))
            })
            .when(grouped, |this| this.bg(rgba(ACCENT_COLOR << 8 | 0x33)))
            .when(editing, |this| this.bg(rgb(BACKGROUND_COLOR)))
            .when(dragging, |this| this.opacity(0.8))
            .when(!editing, |this| {
                this.cursor(CursorStyle::PointingHand).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |board, event, window, cx| {
                        cx.stop_propagation();
                        board.item_mouse_down(id, event, window, cx);
                    }),
                )
            })
            .when(editing, |this| {
                this.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |board, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    board.item_menu(id, event.position, window, cx);
                }),
            )
            .on_hover(cx.listener(move |board, hovered: &bool, _, cx| {
                if *hovered {
                    board.hovered = Some(id);
                } else if board.hovered == Some(id) {
                    board.hovered = None;
                }
                cx.notify();
            }))
            .child(content)
            .children(
                self.highlight(id)
                    .map(|strength| render_highlight(id, strength)),
            )
    }

    fn render_text(
        &self,
        text: &str,
        spans: &[Span],
        zoom: f32,
        selected: bool,
        editing: bool,
    ) -> gpui_kit::AnyElement {
        // Offsets make up for the 1px border around the object.
        let (left, top) = (TEXT_PADDING.0 * zoom - 1.0, TEXT_PADDING.1 * zoom - 1.0);
        let label = div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .right_0()
            .text_size(px(FONT_SIZE * zoom))
            .line_height(px(LINE_HEIGHT * zoom))
            .child(
                StyledText::new(text.to_owned())
                    .with_highlights(spans.iter().map(|s| (s.start..s.end, highlight(&s.style)))),
            );
        // Until it is used, the editor of a selected text only takes keys. It waits out of
        // sight so that clicks reach the object.
        let aside = if editing { 0.0 } else { HIDDEN_EDITOR_OFFSET };
        // The editor pads its text by 4px on each side.
        let editor = selected.then(|| {
            div()
                .absolute()
                .left(px(left - 4.0 - aside))
                .top(px(top))
                .right(px(-4.0 + aside))
                .bottom_0()
                .child(self.render_editor(zoom))
        });
        div()
            .size_full()
            .children(editor)
            .when(!editing, |this| this.child(label))
            .into_any_element()
    }

    fn render_editor(&self, zoom: f32) -> Textarea {
        Textarea::new(&self.editor)
            .appearance(false)
            .bordered(false)
            .with_size(ControlSize::XSmall)
            .text_size(px(FONT_SIZE * zoom))
            .line_height(px(LINE_HEIGHT * zoom))
    }

    fn render_details(&self, window: &Window) -> Option<impl IntoElement + use<>> {
        if self.marquee.is_some() {
            return None;
        }
        let item = self.hovered.and_then(|id| self.item(id))?;
        let rect = self.rect_on_screen(item);
        let (_, height) = viewport(window);
        // Goes above the object when there is no room below it.
        let top = if rect.bottom() + 24.0 < height {
            rect.bottom() + 4.0
        } else {
            rect.y - 22.0
        };
        let text = format!("{} · {}", item.format(), native::format_date(item.added_at));
        Some(
            div()
                .absolute()
                .left(px(rect.x.max(4.0)))
                .top(px(top.max(4.0)))
                .px_1p5()
                .rounded(px(4.0))
                .bg(rgba(0x000000c0))
                .text_size(px(11.0))
                .line_height(px(18.0))
                .whitespace_nowrap()
                .text_color(rgb(MUTED_COLOR))
                .child(text),
        )
    }

    fn render_marquee(&self) -> Option<impl IntoElement + use<>> {
        let rect = self.shown.to_screen(self.marquee_rect()?);
        Some(
            div()
                .absolute()
                .left(px(rect.x))
                .top(px(rect.y))
                .w(px(rect.w))
                .h(px(rect.h))
                .border_1()
                .border_color(rgb(ACCENT_COLOR))
                .bg(rgba(ACCENT_COLOR << 8 | 0x1a)),
        )
    }

    fn render_top_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pinned = self.document.settings.pinned;
        let button = |id: &'static str, icon: &'static str, tooltip: &'static str, active: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.0))
                .rounded(px(5.0))
                .hover(|this| this.bg(rgba(0xffffff1c)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
                .child(svg().path(icon).size(px(14.0)).text_color(rgb(if active {
                    ACCENT_COLOR
                } else {
                    MUTED_COLOR
                })))
        };
        div()
            .id("top-strip")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(TOP_STRIP))
            .px_2()
            .gap_1()
            .flex()
            .items_center()
            .justify_end()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .on_scroll(cx.listener(|board, event, _, cx| board.scroll(event, cx)))
            .child(
                button("pin", "icons/pin.svg", "Always on top", pinned)
                    .on_click(cx.listener(|board, _, window, cx| board.toggle_pin(window, cx))),
            )
            .child(
                button(
                    "reset",
                    "icons/refresh-cw.svg",
                    "Clear the board (⌘Z to undo)",
                    false,
                )
                .on_click(cx.listener(|board, _, window, cx| board.reset(window, cx))),
            )
    }

    fn render_status(&self) -> Option<impl IntoElement + use<>> {
        let text = match (&self.notice, self.importing) {
            (Some(notice), _) => notice.clone(),
            (None, 0) => return None,
            (None, 1) => "Adding a file…".into(),
            (None, count) => format!("Adding {count} files…").into(),
        };
        Some(
            div()
                .absolute()
                .bottom_3()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .max_w(px(480.0))
                        .rounded(px(8.0))
                        .bg(rgba(0x000000d0))
                        .text_size(px(12.0))
                        .child(text),
                ),
        )
    }
}

impl Render for Board {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.step_glide(window);
        self.step_highlights(window);
        let (width, height) = viewport(window);
        let on_top = |item: &Item| {
            let dragged = |drag: &Drag| drag.origin(item.id).is_some();
            self.selected == Some(item.id) || self.drag.as_ref().is_some_and(dragged)
        };
        let mut visible: Vec<&Item> = self
            .document
            .items
            .iter()
            .filter(|item| {
                let rect = self.rect_on_screen(item);
                // The selected one stays, so typing works even when it is scrolled away.
                on_top(item)
                    || (rect.right() > 0.0
                        && rect.bottom() > 0.0
                        && rect.x < width
                        && rect.y < height)
            })
            .collect();
        visible.sort_by_key(|item| on_top(item));
        let items: Vec<_> = visible
            .into_iter()
            .map(|item| self.render_item(item, cx).into_any_element())
            .collect();

        let file_selected = matches!(
            self.selected_item(),
            Some(Item {
                kind: Kind::File { .. },
                ..
            })
        );
        // With no text selected the editor waits out of sight for the first key of a new one.
        let waiting = self.selected_item().and_then(rich_text).is_none();
        let waiting_editor = waiting.then(|| {
            div()
                .absolute()
                .left(px(-HIDDEN_EDITOR_OFFSET))
                .w(px(TEXT_WIDTH))
                .child(self.render_editor(1.0))
        });
        let alpha = u32::from(self.document.settings.opacity.min(100)) * 255 / 100;
        div()
            .id("board")
            .key_context(if file_selected { "BoardFile" } else { "Board" })
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgba(BACKGROUND_COLOR << 8 | alpha))
            .text_color(rgb(TEXT_COLOR))
            .on_action(cx.listener(|board, _: &CopyItem, _, cx| {
                board.copy(cx);
            }))
            .on_action(cx.listener(|board, _: &PreviewItem, window, cx| board.preview(window, cx)))
            .on_action(cx.listener(|board, _: &EditItem, _, cx| board.begin_edit(None, cx)))
            .on_action(cx.listener(|board, _: &DeleteItem, window, cx| board.delete(window, cx)))
            .on_action(
                cx.listener(|board, _: &PasteHere, window, cx| board.paste(true, window, cx)),
            )
            .on_action(cx.listener(|board, _: &FitAll, window, cx| board.fit(window, cx)))
            .on_action(cx.listener(|board, _: &Arrange, window, cx| board.arrange(window, cx)))
            .on_action(cx.listener(|board, _: &RevealItem, _, cx| {
                if let Some(path) = board.selected_item().and_then(|item| board.file_path(item)) {
                    cx.reveal_path(&path);
                }
            }))
            .capture_any_mouse_down(cx.listener(|board, _, _, _| board.stop_glide()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|board, event: &MouseDownEvent, window, cx| {
                    // Otherwise GPUI gives the focus to the board and takes it from the editor.
                    window.prevent_default();
                    if event.click_count == 2 {
                        board.new_text(event.position, window, cx);
                    } else {
                        board.select(None, window, cx);
                        board.start_marquee(event.position);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|board, event: &MouseDownEvent, window, cx| {
                    board.select(None, window, cx);
                    NativeMenu::new()
                        .menu("Paste", Box::new(PasteHere))
                        .menu("Show All Objects", Box::new(FitAll))
                        .menu("Arrange Objects", Box::new(Arrange))
                        .show(event.position, window, cx);
                }),
            )
            .on_mouse_move(
                cx.listener(|board, event, window, cx| board.mouse_move(event, window, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|board, _: &MouseUpEvent, window, cx| board.mouse_up(window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|board, _: &MouseUpEvent, window, cx| board.mouse_up(window, cx)),
            )
            .on_scroll(cx.listener(|board, event, _, cx| board.scroll(event, cx)))
            .on_pinch(cx.listener(|board, event: &PinchEvent, _, cx| {
                let anchor = (event.position.x.into(), event.position.y.into());
                board.zoom(anchor, 1.0 + event.delta, cx);
            }))
            .children(waiting_editor)
            .children(items)
            .children(self.render_details(window))
            .children(self.render_marquee())
            .child(self.render_top_strip(cx))
            .children(self.render_status())
    }
}

/// Drawn over an object that was just added: a pen line around it and a handwritten "new!".
fn render_highlight(id: u64, strength: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let (x, y): (f32, f32) = (bounds.origin.x.into(), bounds.origin.y.into());
            let (w, h): (f32, f32) = (bounds.size.width.into(), bounds.size.height.into());
            for (pass, width) in [(0, 2.0), (1, 1.2)] {
                let line = sketch::frame(w, h, id * 2 + pass);
                draw_stroke(&line, (x, y), width, rgb(NEW_COLOR), window);
            }

            let origin = (x + w - sketch::NEW_WIDTH - 4.0, y - 5.0);
            // The dark outline keeps the word readable on top of light objects.
            for (width, color) in [(5.0, BACKGROUND_COLOR), (2.0, NEW_COLOR)] {
                for stroke in sketch::new_word() {
                    draw_stroke(&stroke, origin, width, rgb(color), window);
                }
            }
        },
    )
    .absolute()
    .inset(px(-5.0))
    .opacity(strength)
}

/// Draws a smooth line through the points, which are relative to the origin.
fn draw_stroke(
    points: &[(f32, f32)],
    (x, y): (f32, f32),
    width: f32,
    color: Rgba,
    window: &mut Window,
) {
    let [first, .., last] = points else { return };
    let at = |(dx, dy): (f32, f32)| point(px(x + dx), px(y + dy));
    let options = StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..StrokeOptions::default()
    };
    let mut path = PathBuilder::default().with_style(PathStyle::Stroke(options));
    path.move_to(at(*first));
    for pair in points[1..].windows(2) {
        let middle = ((pair[0].0 + pair[1].0) / 2.0, (pair[0].1 + pair[1].1) / 2.0);
        path.curve_to(at(middle), at(pair[0]));
    }
    path.line_to(at(*last));
    // Only a degenerate line fails to build, and then there is nothing to draw.
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

pub fn background_appearance(settings: Settings) -> WindowBackgroundAppearance {
    if settings.blur {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Transparent
    }
}

/// The part of the window where a new object is fully visible.
fn free_area((width, height): (f32, f32)) -> Rect {
    Rect::new(GAP, TOP_STRIP, width - 2.0 * GAP, height - TOP_STRIP - GAP)
}

fn viewport(window: &Window) -> (f32, f32) {
    let size = window.viewport_size();
    (size.width.into(), size.height.into())
}

async fn import(store: &Store, content: Content) -> Result<Imported> {
    let (folder, name) = match content {
        Content::Path(path) => store.import_path(&path)?,
        Content::Temporary(path) => {
            let result = store.import_path(&path);
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(error) = removed {
                eprintln!("whiteboard: cannot remove {}: {error}", path.display());
            }
            result?
        }
        Content::Bytes { name, bytes } => store.import_bytes(&name, &bytes)?,
        Content::Text(_) => anyhow::bail!("text is not imported as a file"),
    };
    let thumbnail = store.thumbnail(&folder);
    let written =
        native::write_thumbnail(store.file(&folder, &name), thumbnail.clone(), THUMBNAIL).await;
    // A file without a preview is still worth keeping, so this only falls back to an icon.
    let size = written.and_then(|()| png_size(&thumbnail));
    if let Err(error) = &size {
        eprintln!("whiteboard: no thumbnail for {name}: {error:#}");
    }
    let has_thumbnail = size.is_ok();
    let (w, h) = size.map_or((MIN_FILE_WIDTH, 64.0), |(w, h)| {
        // Thumbnails are written at 2x.
        let (w, h) = (w as f32 / 2.0, h as f32 / 2.0);
        let scale = (THUMBNAIL.0 / w).min(THUMBNAIL.1 / h).min(1.0);
        ((w * scale).max(MIN_FILE_WIDTH), (h * scale).max(24.0))
    });
    Ok(Imported {
        kind: Kind::File {
            folder,
            name,
            thumbnail: has_thumbnail,
        },
        size: (w, h + CAPTION_HEIGHT),
    })
}

/// Reads the size from a PNG header.
fn png_size(path: &std::path::Path) -> Result<(u32, u32)> {
    use std::io::Read as _;
    let mut header = [0u8; 24];
    std::fs::File::open(path)?.read_exact(&mut header)?;
    let number = |at: usize| {
        u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    let (width, height) = (number(16), number(20));
    anyhow::ensure!(
        &header[1..4] == b"PNG" && width > 0 && height > 0,
        "not a PNG image"
    );
    Ok((width, height))
}

/// Puts the dragged objects back where they were.
fn restore(items: &mut [Item], drag: &Drag) {
    for item in items {
        if let Some(origin) = drag.origin(item.id) {
            item.rect = origin;
        }
    }
}

fn rich_text(item: &Item) -> Option<RichText> {
    match &item.kind {
        Kind::Text { text, spans } => Some(RichText {
            text: text.clone(),
            spans: spans.clone(),
        }),
        Kind::File { .. } => None,
    }
}

fn highlight(style: &Style) -> HighlightStyle {
    let (color, background) = style.colors();
    let is_link = style.link.is_some();
    // On a highlighted background the link keeps the color chosen for it.
    let color = match background {
        None if is_link => Some(ACCENT_COLOR),
        _ => color,
    };
    HighlightStyle {
        color: color.map(|color| rgb(color).into()),
        font_weight: style.bold.then_some(FontWeight::BOLD),
        font_style: style.italic.then_some(FontStyle::Italic),
        background_color: background.map(|color| rgb(color).into()),
        underline: (style.underline || is_link).then(|| UnderlineStyle {
            thickness: px(1.0),
            ..Default::default()
        }),
        strikethrough: style.strikethrough.then(|| StrikethroughStyle {
            thickness: px(1.0),
            ..Default::default()
        }),
        fade_out: None,
    }
}

fn decorations(spans: &[Span]) -> Vec<TextDecoration> {
    spans
        .iter()
        .map(|span| TextDecoration::new(span.start..span.end, highlight(&span.style)))
        .collect()
}

/// Lays text out at 100% zoom. One entry per line of `text`.
fn shape(text: &str, spans: &[Span], window: &Window, cx: &App) -> Vec<WrappedLine> {
    let style = TextStyle {
        font_family: cx.theme().font_family.clone(),
        ..Default::default()
    };
    let mut runs: Vec<TextRun> = Vec::new();
    let mut end = 0;
    for span in spans {
        runs.push(style.to_run(span.start - end));
        let look = style.clone().highlight(highlight(&span.style));
        runs.push(look.to_run(span.end - span.start));
        end = span.end;
    }
    runs.push(style.to_run(text.len() - end));
    runs.retain(|run| run.len > 0);
    window
        .text_system()
        .shape_text(
            SharedString::from(text.to_owned()),
            px(FONT_SIZE),
            &runs,
            Some(px(TEXT_WIDTH)),
            None,
        )
        .map(|lines| lines.into_vec())
        .unwrap_or_default()
}

fn measure(text: &str, spans: &[Span], window: &Window, cx: &App) -> (f32, f32) {
    let (mut width, mut height) = (0f32, 0f32);
    for line in shape(text, spans, window, cx) {
        let size = line.size(px(LINE_HEIGHT));
        width = width.max(size.width.into());
        height += f32::from(size.height);
    }
    (
        width.ceil().max(MIN_TEXT_WIDTH) + 2.0 * TEXT_PADDING.0 + TEXT_SLACK,
        height.max(LINE_HEIGHT) + 2.0 * TEXT_PADDING.1,
    )
}

/// The byte index of the character closest to a point inside the text.
fn index_at(text: &str, spans: &[Span], (x, y): (f32, f32), window: &Window, cx: &App) -> usize {
    let mut top = 0.0;
    let mut start = 0;
    for line in shape(text, spans, window, cx) {
        let height = f32::from(line.size(px(LINE_HEIGHT)).height);
        if y < top + height {
            let position = point(px(x.max(0.0)), px((y - top).max(0.0)));
            let (Ok(index) | Err(index)) =
                line.closest_index_for_position(position, px(LINE_HEIGHT));
            return (start + index).min(text.len());
        }
        top += height;
        start += line.len() + 1;
    }
    text.len()
}
