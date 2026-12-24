//! The board view: objects, gestures, keyboard and persistence.

use std::{
    collections::HashMap,
    ops::Range,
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
    Action, App, Bounds, Context, CursorStyle, Entity, FocusHandle, FontStyle, FontWeight,
    HighlightStyle, ImageSource, ImgResourceLoader, Keystroke, LineCap, LineJoin, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MousePressureEvent, MouseUpEvent, ObjectFit,
    PathBuilder, PathStyle, PinchEvent, Pixels, Point, PressureStage, Resource, Rgba, ScrollEvent,
    SharedString, StrikethroughStyle, StrokeOptions, StyledText, Subscription, Task, TextRun,
    TextStyle, UnderlineStyle, Window, WindowBackgroundAppearance, WrappedLine, actions, canvas,
    div, fill, img, point, px, rgb, rgba, size, svg,
};

use crate::{
    geometry::{
        self, Camera, Edges, GAP, Rect, nearest_free, nearest_free_shift, place_at_center,
        place_below,
    },
    groups::{self, Unit, unit_of, units},
    history::{History, Step},
    native::{self, Content, Event},
    richtext::{Change, RichText, Span, Style, Transform, is_web_link},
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
        GroupItems,
        UngroupItems,
        PasteHere,
        FitAll,
        Arrange
    ]
);

/// Changes the highlighted text.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = whiteboard, no_json)]
struct Format(Transform);

const FONT_SIZE: f32 = 14.0;
const LINE_HEIGHT: f32 = 20.0;
const TEXT_WIDTH: f32 = 360.0;
const TEXT_PADDING: (f32, f32) = (8.0, 6.0);
/// Room for the caret, and for rounding when the board is zoomed.
const TEXT_SLACK: f32 = 6.0;
const MIN_TEXT_WIDTH: f32 = 24.0;
const CODE_FONT: &str = "Menlo";
const HIDDEN_EDITOR_OFFSET: f32 = 100_000.0;
const THUMBNAIL: (f32, f32) = (220.0, 160.0);
/// Longest side of the picture used once an object is enlarged. Quick Look fails for a square
/// picture of about 1000 (2000 pixels).
const LARGE_THUMBNAIL: f32 = 800.0;
const MIN_FILE_WIDTH: f32 = 96.0;
/// The narrowest a file can be made by hand.
const MIN_RESIZED_FILE: f32 = 48.0;
const CAPTION_HEIGHT: f32 = 22.0;
const TOP_STRIP: f32 = 28.0;
const MARGIN: f32 = 40.0;
/// How far the frame of a group reaches around its objects.
const GROUP_MARGIN: f32 = 6.0;
/// The width of the border that can be dragged to resize an object, and how much of it is outside.
const HANDLE: (f32, f32) = (8.0, 6.0);
const CORNER: f32 = 8.0;
/// The largest size of the minimap. It is smaller in a narrow window.
const MAP_SIZE: (f32, f32) = (160.0, 110.0);
/// While the pointer is elsewhere.
const MAP_OPACITY: f32 = 0.1;
const MAP_MARGIN: f32 = 12.0;
const MAP_PADDING: f32 = 6.0;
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
    /// Set when the drag resizes the object instead of moving it.
    resize: Option<Resize>,
}

#[derive(Clone, Copy)]
struct Resize {
    edges: Edges,
    /// The `Item::size` from before.
    size: Option<(f32, f32)>,
}

/// A press on the minimap, which may become a drag.
struct MapDrag {
    /// The map as it was at the press. It must not change under the pointer.
    map: Camera,
    start: Point<Pixels>,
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
    /// The objects that were selected before, and stay so.
    base: Vec<u64>,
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
    on_settings: Box<dyn Fn(Settings)>,
    focus: FocusHandle,
    /// Edits the selected text, or takes the first key of a new one. It always has the focus,
    /// so that key goes through the input method like any other.
    editor: Entity<TextareaState>,
    selected: Option<u64>,
    /// Objects selected together. Empty while there is a `selected` one.
    picked: Vec<u64>,
    map_drag: Option<MapDrag>,
    marquee: Option<Marquee>,
    editing: bool,
    before_edit: Option<Vec<Item>>,
    history: History,
    /// Folders of enlarged files, and whether their large thumbnail is ready.
    large: HashMap<String, bool>,
    /// What was highlighted when the mouse button went down, which clears it in the editor.
    highlight: Range<usize>,
    /// The highlighted text that was force clicked. Its menu opens when the button is released.
    forced: Option<Range<usize>>,
    /// Set if the last key was undo or redo, so the editor's change brings back an old state.
    history_key: Option<Step>,
    /// The input method was in the middle of a word at the last change.
    composing: bool,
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
        on_settings: impl Fn(Settings) + 'static,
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
        let mut board = Self {
            store,
            shown: document.camera,
            glide: None,
            progress: 1.0,
            fresh: Vec::new(),
            document,
            on_settings: Box::new(on_settings),
            focus,
            editor,
            selected: None,
            picked: Vec::new(),
            map_drag: None,
            marquee: None,
            editing: false,
            before_edit: None,
            history: History::default(),
            large: HashMap::new(),
            highlight: 0..0,
            forced: None,
            history_key: None,
            composing: false,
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
        };
        board.load_large_thumbnails(cx);
        board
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

    /// The space taken by all units but those of the given objects.
    fn taken_except(&self, ids: &[u64]) -> Vec<Rect> {
        units(&self.document.items)
            .into_iter()
            .filter(|unit| !unit.ids.iter().any(|id| ids.contains(id)))
            .map(|unit| unit.rect)
            .collect()
    }

    /// Frees an object that has grown from its neighbours. Its group moves as a whole.
    fn settle(&mut self, id: u64) {
        let Some(unit) = unit_of(&self.document.items, id) else {
            return;
        };
        let items = self.document.items.iter();
        let fellows: Vec<Rect> = items
            .filter(|item| item.id != id && unit.ids.contains(&item.id))
            .map(|item| item.rect)
            .collect();
        if let Some(item) = self.item_mut(id) {
            item.rect = nearest_free(item.rect, &fellows);
        }
        self.settle_unit(id);
    }

    /// Moves the unit of an object to the closest free spot.
    fn settle_unit(&mut self, id: u64) {
        let Some(Unit { ids, rect, .. }) = unit_of(&self.document.items, id) else {
            return;
        };
        let free = nearest_free(rect, &self.taken_except(&ids));
        let (dx, dy) = (free.x - rect.x, free.y - rect.y);
        for item in &mut self.document.items {
            if ids.contains(&item.id) {
                item.rect = item.rect.at(item.rect.x + dx, item.rect.y + dy);
            }
        }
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
        if let Some(before) = &self.before_edit {
            return before.clone();
        }
        let mut items = self.document.items.clone();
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
        self.load_large_thumbnails(cx);
        cx.notify();
    }

    /// Gets sharper pictures for the files that were enlarged.
    fn load_large_thumbnails(&mut self, cx: &mut Context<Self>) {
        // The size is not settled yet.
        if self.drag.is_some() {
            return;
        }
        for item in &self.document.items {
            let Kind::File {
                folder,
                name,
                thumbnail: true,
            } = &item.kind
            else {
                continue;
            };
            let enlarged =
                item.rect.w > THUMBNAIL.0 + 1.0 || item.rect.h - CAPTION_HEIGHT > THUMBNAIL.1 + 1.0;
            if !enlarged || self.large.contains_key(folder) {
                continue;
            }
            self.large.insert(folder.clone(), false);
            let (store, folder, name) = (self.store.clone(), folder.clone(), name.clone());
            cx.spawn(async move |board, cx| {
                match write_large_thumbnail(&store, &folder, &name).await {
                    // The board is gone only when the app is quitting.
                    Ok(()) => {
                        let _ = board.update(cx, |board, cx| {
                            board.large.insert(folder, true);
                            cx.notify();
                        });
                    }
                    // The small one is still shown.
                    Err(error) => eprintln!("whiteboard: no large thumbnail for {name}: {error:#}"),
                }
            })
            .detach();
        }
    }

    /// The sharpest picture of a file that is loaded.
    fn picture(&self, folder: &str, window: &mut Window, cx: &mut App) -> ImageSource {
        if self.large.get(folder) == Some(&true) {
            let large = Resource::Path(self.store.large_thumbnail(folder).into());
            // Draws the window again when it is loaded.
            if let Some(Ok(image)) = window.use_asset::<ImgResourceLoader>(&large, cx) {
                return image.into();
            }
        }
        self.store.thumbnail(folder).into()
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
            Event::DoubleTap(at) => self.focus_on(at, window, cx),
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
        (self.on_settings)(self.document.settings);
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
                    let size = measure(&text, &spans, TEXT_WIDTH, window, cx);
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
        let mut others = self.taken_except(&[]);
        // Undoing the edit or drag in progress must not put an object on top of this one.
        others.extend(units(&before).iter().map(|unit| unit.rect));
        let center = self
            .document
            .camera
            .to_board((viewport.0 / 2.0, (viewport.1 + TOP_STRIP) / 2.0));
        // Ids only grow, so the highest one is the object added last.
        let last = units(&self.document.items)
            .into_iter()
            .max_by_key(|unit| unit.ids.iter().max().copied())
            .map(|unit| unit.rect);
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
            size: None,
            group: None,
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
        if formatted {
            edited.insert(range, &text);
        } else {
            // It takes the look of the text around it, as if it was typed.
            edited.edit(value.clone());
        }
        if edited.text == value {
            self.history.record(edited.clone(), false);
            self.set_text(id, edited, window, cx);
        }
    }

    // MARK: Selecting and editing

    fn select(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_edit(window, cx);
        self.picked.clear();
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
        self.picked = ids;
    }

    /// The selected objects, with all of the group of a single one.
    fn selected_units(&self) -> Vec<u64> {
        match self.selected {
            Some(id) => unit_of(&self.document.items, id).map_or(Vec::new(), |unit| unit.ids),
            None => self.picked.clone(),
        }
    }

    /// Adds an object, with its group, to the selected ones, or takes it out.
    fn toggle(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_edit(window, cx);
        let Some(unit) = unit_of(&self.document.items, id) else {
            return;
        };
        let mut ids = self.selected_units();
        if ids.contains(&id) {
            ids.retain(|id| !unit.ids.contains(id));
        } else {
            ids.extend(unit.ids);
        }
        self.select_all(ids, window, cx);
    }

    /// Selects an object, or all of the group it is in.
    fn select_unit(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(unit) = unit_of(&self.document.items, id) {
            self.select_all(unit.ids, window, cx);
        }
    }

    fn begin_edit(&mut self, caret: Option<usize>, cx: &mut Context<Self>) {
        if !self.editing {
            self.before_edit = Some(self.settled_items());
            self.editing = true;
            if let Some(text) = self.selected_item().and_then(rich_text) {
                self.history.start(text);
            }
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
        let composed = std::mem::replace(&mut self.composing, composing) && !composing;
        let selected = self.selected_item();
        let Some((id, mut text)) = selected.and_then(|item| Some((item.id, rich_text(item)?)))
        else {
            return self.typed(value, composing, window, cx);
        };
        if text.text == value && !composing {
            if composed {
                self.history.close();
                self.format_typed(id, &text, window, cx);
            }
            return;
        }
        let typed = value.len() > text.text.len() && !composing && self.history_key.is_none();
        self.begin_edit(None, cx);
        match self.history_key {
            Some(step) => match self.history.follow(step, &value) {
                Some(look) => text = look,
                None => {
                    text.edit(value);
                    self.history.start(text.clone());
                }
            },
            None => {
                text.edit(value);
                self.history.record(text.clone(), composing);
            }
        }
        if !(typed && self.format_typed(id, &text, window, cx)) {
            self.set_text(id, text, window, cx);
        }
    }

    /// Formats the Markdown whose last marker was just typed, or carries on a list. Returns
    /// false if there is neither.
    fn format_typed(
        &mut self,
        id: u64,
        text: &RichText,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let caret = self.editor.read(cx).selected_range();
        if !caret.is_empty() {
            return false;
        }
        let markdown = text.markdown_before(caret.end).map(|(range, new)| {
            let end = range.start + new.text.len();
            Change {
                range,
                new,
                selection: end..end,
            }
        });
        let Some(change) = markdown.or_else(|| text.list_before(caret.end)) else {
            return false;
        };
        self.apply(id, text, change, window, cx);
        true
    }

    /// Changes a part of the text that is being edited, as one step for undo.
    fn apply(
        &mut self,
        id: u64,
        text: &RichText,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Change {
            range,
            new,
            selection,
        } = change;
        let mut changed = text.clone();
        changed.insert(range.clone(), &new);
        if changed.text == text.text {
            self.history.record_restyled(changed.clone());
        } else {
            self.history.record(changed.clone(), false);
            // One step for the editor's undo, unlike setting its whole text.
            self.editor.update(cx, |editor, cx| {
                editor.set_selected_range(range, cx);
                editor.replace(new.text, window, cx);
            });
        }
        self.set_text(id, changed, window, cx);
        self.editor
            .update(cx, |editor, cx| editor.set_selected_range(selection, cx));
    }

    /// Changes the highlighted text.
    fn transform(&mut self, transform: Transform, window: &mut Window, cx: &mut Context<Self>) {
        let range = self.editor.read(cx).selected_range();
        if !self.editing || range.is_empty() {
            return;
        }
        let Some((id, text)) = self
            .selected_item()
            .and_then(|item| Some((item.id, rich_text(item)?)))
        else {
            return;
        };
        if let Some(change) = text.transform(range, transform) {
            self.apply(id, &text, change, window, cx);
        }
    }

    /// Undoes or redoes a change of only the formatting. Returns false if the next step is the
    /// editor's.
    fn step_format(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.selected else {
            return false;
        };
        if let Some(text) = self.history.restyle(step) {
            self.set_text(id, text, window, cx);
            return true;
        }
        step == Step::Redo && self.history.ends_restyled()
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
        self.picked.clear();
        let before = self.document.items.clone();
        let viewport = viewport(window);
        let area = free_area(viewport);
        let mut camera = self.document.camera;
        let center = camera.to_board((viewport.0 / 2.0, (viewport.1 + TOP_STRIP) / 2.0));
        let size = measure(&value, &[], TEXT_WIDTH, window, cx);
        let rect = place_at_center(center, size, &self.taken_except(&[]));
        let id = self.push_text(rect);
        // Not through `select`: setting the editor's text would end the input method's word.
        self.selected = Some(id);
        self.editing = true;
        self.before_edit = Some(before);
        self.history.start(RichText::plain(""));
        self.history.record(RichText::plain(&value), composing);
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
            size: None,
            group: None,
        });
        id
    }

    fn set_text(
        &mut self,
        id: u64,
        RichText { text, spans }: RichText,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wanted = self.item(id).and_then(|item| item.size);
        let size = text_size(&text, &spans, wanted, window, cx);
        self.editor.update(cx, |editor, cx| {
            editor.set_decorations(decorations(&spans), cx)
        });
        if let Some(item) = self.item_mut(id) {
            item.kind = Kind::Text { text, spans };
            (item.rect.w, item.rect.h) = size;
        }
        self.changed(cx);
    }

    /// Drops the empty list items, blank lines and spaces left around a typed text.
    fn trim(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.item(id).and_then(rich_text) else {
            return;
        };
        let trimmed = text.clone().without_empty_items().trimmed();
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
        let text = self.item(id).and_then(rich_text);
        if text.is_some_and(|text| text.text.trim().is_empty()) {
            self.document.items.retain(|item| item.id != id);
            groups::dissolve_small(&mut self.document.items);
            self.selected = None;
        } else if before != self.document.items {
            // The text may have grown into a neighbour.
            self.settle(id);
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
        let (w, h) = measure("", &[], TEXT_WIDTH, window, cx);
        let rect = nearest_free(Rect::new(x, y - h / 2.0, w, h), &self.taken_except(&[]));
        let id = self.push_text(rect);
        self.select(Some(id), window, cx);
        self.editing = true;
        self.before_edit = Some(before);
        self.history.start(RichText::plain(""));
        self.changed(cx);
    }

    // MARK: Commands

    /// Returns false when nothing was copied.
    fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.picked.is_empty() {
            self.show_notice("Copying works on one text or file at a time".into(), cx);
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
        let mut ids = std::mem::take(&mut self.picked);
        ids.extend(self.selected);
        if ids.is_empty() {
            return;
        }
        self.checkpoint(self.document.items.clone());
        self.document.items.retain(|item| !ids.contains(&item.id));
        groups::dissolve_small(&mut self.document.items);
        self.select(None, window, cx);
        self.changed(cx);
    }

    /// Makes the selected objects act as one.
    fn join(&mut self, cx: &mut Context<Self>) {
        self.cancel_drag();
        let before = self.document.items.clone();
        let ids = self.picked.clone();
        if !groups::join(&mut self.document.items, &ids) {
            return self.show_notice("Select two or more objects to group them".into(), cx);
        }
        // An object that is not in the group may be between those that are.
        self.settle_unit(ids[0]);
        let moved = before
            .iter()
            .zip(&self.document.items)
            .filter(|(old, new)| old.rect != new.rect)
            .map(|(old, _)| (old.id, old.rect))
            .collect();
        self.checkpoint(before);
        self.glide_with(moved, self.document.camera, cx);
    }

    fn split(&mut self, cx: &mut Context<Self>) {
        self.cancel_drag();
        let before = self.settled_items();
        let mut ids = self.picked.clone();
        ids.extend(self.selected);
        if !groups::split(&mut self.document.items, &ids) {
            return self.show_notice("The selected objects are not in a group".into(), cx);
        }
        self.checkpoint(before);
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
        if let Some(bounds) = self.taken_except(&[]).into_iter().reduce(Rect::union) {
            let (width, height) = viewport(window);
            let area = (width - 2.0 * MARGIN, height - TOP_STRIP - 2.0 * MARGIN);
            let units = units(&before);
            let sizes: Vec<_> = units.iter().map(|u| (u.rect.w, u.rect.h)).collect();
            let corners = geometry::arrange(&sizes, (area.0.max(1.0), area.1.max(1.0)));
            for (unit, (x, y)) in units.iter().zip(corners) {
                let shift = (bounds.x + x - unit.rect.x, bounds.y + y - unit.rect.y);
                for item in &mut self.document.items {
                    if unit.ids.contains(&item.id) {
                        item.rect = item.rect.at(item.rect.x + shift.0, item.rect.y + shift.1);
                    }
                }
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
        let mut camera = Camera::fit(&self.taken_except(&[]), (width, height - TOP_STRIP), MARGIN);
        camera.pan.1 += TOP_STRIP;
        camera
    }

    /// Centres what is at this point of the window and enlarges it, or goes back to showing
    /// everything if that was done already.
    fn focus_on(&mut self, at: (f32, f32), window: &Window, cx: &mut Context<Self>) {
        let (width, height) = viewport(window);
        let area = Rect::new(0.0, TOP_STRIP, width, height - TOP_STRIP);
        let (x, y) = self.shown.to_board(at);
        let spot = Rect::new(x, y, 0.0, 0.0);
        let units = units(&self.document.items);
        let camera = match units.iter().rfind(|unit| unit.rect.contains(&spot)) {
            Some(unit) => Camera::focus(unit.rect, area, MARGIN),
            None if self.document.camera.zoom < 0.99 => {
                let mut camera = Camera::default();
                camera.center_on(spot, area);
                camera
            }
            None => self.fit_camera(window),
        };
        let now = self.document.camera;
        let there = (camera.zoom / now.zoom - 1.0).abs() < 0.01
            && (camera.pan.0 - now.pan.0).abs() < 1.0
            && (camera.pan.1 - now.pan.1).abs() < 1.0;
        let camera = if there {
            self.fit_camera(window)
        } else {
            camera
        };
        self.glide_to(camera, cx);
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
        let step = if modifiers.shift {
            Step::Redo
        } else {
            Step::Undo
        };
        self.history_key = (name == "z" && command).then_some(step);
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
                "z" if command => self.step_format(step, window, cx),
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
            "g" if command && modifiers.shift => self.split(cx),
            "g" if command => self.join(cx),
            "a" if command && modifiers.shift => self.arrange(window, cx),
            "a" if command => {
                let ids = self.document.items.iter().map(|item| item.id).collect();
                self.select_all(ids, window, cx);
            }
            "backspace" | "delete" if plain => self.delete(window, cx),
            "escape" if plain && (self.selected.is_some() || !self.picked.is_empty()) => {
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
        if event.modifiers.platform
            && let Some(link) = self.link_at(id, event.position, window, cx)
        {
            return cx.open_url(&link);
        }
        if adds(&event.modifiers) {
            return self.toggle(id, window, cx);
        }
        if event.click_count != 2 {
            return self.pick(id, event.position, window, cx);
        }
        // Also reaches a single object of a group.
        if self.selected != Some(id) || self.editing {
            self.select(Some(id), window, cx);
        }
        match self.text_index(id, event.position, window, cx) {
            Some(caret) => self.begin_edit(Some(caret), cx),
            None => self.preview(window, cx),
        }
        self.drag = None;
    }

    /// The byte of a text object that is closest to a point of the window.
    fn text_index(&self, id: u64, at: Point<Pixels>, window: &Window, cx: &App) -> Option<usize> {
        let item = self.item(id)?;
        let Kind::Text { text, spans } = &item.kind else {
            return None;
        };
        let camera = self.document.camera;
        let (x, y) = camera.to_board((at.x.into(), at.y.into()));
        let inside = (
            x - item.rect.x - TEXT_PADDING.0,
            y - item.rect.y - TEXT_PADDING.1,
        );
        let wrap = wrap_width(item.size);
        Some(index_at(text, spans, inside, wrap, window, cx))
    }

    fn link_at(&self, id: u64, at: Point<Pixels>, window: &Window, cx: &App) -> Option<String> {
        let index = self.text_index(id, at, window, cx)?;
        let text = rich_text(self.item(id)?)?;
        let link = text.link_at(index).filter(|link| is_web_link(link));
        link.map(str::to_owned)
    }

    /// Selects the unit of an object, and moves everything selected with the pointer.
    fn pick(&mut self, id: u64, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let grouped = self.item(id).is_some_and(|item| item.group.is_some());
        let selected = self.selected == Some(id) && !self.editing && !grouped;
        if !selected && !self.picked.contains(&id) {
            self.select_unit(id, window, cx);
        }
        self.drag = Some(Drag {
            id,
            start: at,
            origins: self
                .document
                .items
                .iter()
                .filter(|item| item.id == id || self.picked.contains(&item.id))
                .map(|item| (item.id, item.rect))
                .collect(),
            moved: false,
            resize: None,
        });
    }

    fn handle_mouse_down(
        &mut self,
        id: u64,
        edges: Edges,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.item(id) else { return };
        if event.click_count == 2 {
            return self.reset_size(id, window, cx);
        }
        self.drag = Some(Drag {
            id,
            start: event.position,
            origins: vec![(id, item.rect)],
            moved: false,
            resize: Some(Resize {
                edges,
                size: item.size,
            }),
        });
    }

    /// Lets a text have the size it needs again.
    fn reset_size(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_drag();
        let before = self.document.items.clone();
        let Some(item) = self.item_mut(id).filter(|item| item.size.is_some()) else {
            return;
        };
        item.size = None;
        if let Some(text) = self.item(id).and_then(rich_text) {
            self.set_text(id, text, window, cx);
        }
        // During an edit, the end of it takes care of these.
        if !self.editing {
            self.settle(id);
            self.checkpoint(before);
        }
    }

    fn resize(
        &mut self,
        id: u64,
        origin: Rect,
        Resize { edges, size }: Resize,
        shift: (f32, f32),
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.item(id) else { return };
        let (size, rect) = match &item.kind {
            Kind::Text { text, spans } => {
                let min = (
                    MIN_TEXT_WIDTH + 2.0 * TEXT_PADDING.0 + TEXT_SLACK,
                    LINE_HEIGHT + 2.0 * TEXT_PADDING.1,
                );
                let pulled = edges.resize(origin, shift, min);
                // Unless it is pulled too, the height follows the text.
                let height = if edges.top || edges.bottom {
                    pulled.h
                } else {
                    size.map_or(0.0, |size| size.1)
                };
                let size = Some((pulled.w, height));
                let actual = text_size(text, spans, size, window, cx);
                (size, edges.sized(origin, actual))
            }
            Kind::File { .. } => {
                let rect = edges.scale(origin, shift, MIN_RESIZED_FILE, CAPTION_HEIGHT);
                (None, rect)
            }
        };
        if let Some(item) = self.item_mut(id) {
            (item.size, item.rect) = (size, rect);
        }
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.map_drag.is_some() {
            return self.move_map(event, window, cx);
        }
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
        if let (Some(resize), Some(origin)) = (drag.resize, drag.origin(drag.id)) {
            let (id, shift) = (drag.id, (dx / zoom, dy / zoom));
            return self.resize(id, origin, resize, shift, window, cx);
        }
        for item in &mut self.document.items {
            if let Some(origin) = drag.origin(item.id) {
                item.rect = item.rect.at(origin.x + dx / zoom, origin.y + dy / zoom);
            }
        }
        cx.notify();
    }

    fn start_marquee(&mut self, at: Point<Pixels>, base: Vec<u64>) {
        self.marquee = Some(Marquee {
            start: self.document.camera.to_board((at.x.into(), at.y.into())),
            from: at,
            to: at,
            moved: false,
            base,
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
        if marquee.moved && self.selected.is_some() {
            // It is one of several from now on. Selecting nothing also ends the marquee.
            let marquee = self.marquee.take();
            self.select(None, window, cx);
            self.marquee = marquee;
        }
        self.update_marquee(cx);
    }

    /// Selects what the rectangle touches now.
    fn update_marquee(&mut self, cx: &mut Context<Self>) {
        if let Some(area) = self.marquee_rect() {
            let base = self.marquee.as_ref().map_or(&[][..], |m| &m.base);
            self.picked = units(&self.document.items)
                .into_iter()
                .filter(|unit| {
                    unit.rect.intersects(&area) || unit.ids.iter().any(|id| base.contains(id))
                })
                .flat_map(|unit| unit.ids)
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
            let ids = std::mem::take(&mut self.picked);
            self.select_all(ids, window, cx);
        }
    }

    fn mouse_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.map_drag = None;
        self.finish_marquee(window, cx);
        self.drop_item(window, cx);
    }

    fn mouse_pressed(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut App) {
        self.stop_glide();
        self.forced = None;
        self.highlight = if self.editing {
            self.editor.read(cx).selected_range()
        } else {
            0..0
        };
        let at = Rect::new(event.position.x.into(), event.position.y.into(), 0.0, 0.0);
        let on_text = self
            .selected_item()
            .is_some_and(|item| self.rect_on_screen(item).contains(&at));
        if event.button == MouseButton::Right && on_text && !self.highlight.is_empty() {
            // Keeps the press from the editor and from the object, which have menus of their own.
            window.prevent_default();
            cx.stop_propagation();
            self.forced = Some(self.highlight.clone());
        }
    }

    /// A force click on highlighted text will open its menu.
    fn force_click(&mut self, event: &MousePressureEvent, cx: &mut Context<Self>) {
        if event.stage != PressureStage::Force || !self.editing || self.forced.is_some() {
            return;
        }
        let now = self.editor.read(cx).selected_range();
        let before = self.highlight.clone();
        let range = if !before.is_empty() && before.start <= now.start && now.end <= before.end {
            before
        } else {
            now
        };
        if !range.is_empty() {
            self.forced = Some(range.clone());
            self.editor
                .update(cx, |editor, cx| editor.set_selected_range(range, cx));
        }
    }

    /// Opens the menu of force clicked text. Not before the button is released, as the menu
    /// would keep the release from the editor.
    fn open_forced_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(range) = self.forced.take() else {
            return;
        };
        cx.defer_in(window, move |board, window, cx| {
            if !board.editing {
                return;
            }
            // The pointer may have changed it on the way.
            board.editor.update(cx, |editor, cx| {
                editor.set_selected_range(range.clone(), cx)
            });
            if let Some(text) = board.selected_item().and_then(rich_text) {
                format_menu(&text, range).show(position, window, cx);
            }
        });
    }

    /// Where the minimap is in the window, and how it shows the board.
    fn map(&self, window: &Window) -> Option<(Rect, Camera)> {
        let bounds = units(&self.document.items)
            .into_iter()
            .map(|unit| unit.rect)
            .reduce(Rect::union)?;
        let (width, height) = viewport(window);
        let scale = (width * 0.3 / MAP_SIZE.0).min(1.0);
        let size = (MAP_SIZE.0 * scale, MAP_SIZE.1 * scale);
        let place = Rect::new(
            width - MAP_MARGIN - size.0,
            height - MAP_MARGIN - size.1,
            size.0,
            size.1,
        );
        let map = match &self.map_drag {
            Some(drag) => drag.map,
            None => Camera::overview(bounds.union(self.view(window)), size, MAP_PADDING),
        };
        Some((place, map))
    }

    /// The part of the board that is in the window now.
    fn view(&self, window: &Window) -> Rect {
        let (width, height) = viewport(window);
        self.shown
            .view(Rect::new(0.0, TOP_STRIP, width, height - TOP_STRIP))
    }

    /// The camera that centres the point of the board under this point of the minimap.
    fn camera_from_map(&self, at: Point<Pixels>, window: &Window) -> Option<Camera> {
        let (place, map) = self.map(window)?;
        let (x, y) = map.to_board((f32::from(at.x) - place.x, f32::from(at.y) - place.y));
        let (width, height) = viewport(window);
        let mut camera = self.document.camera;
        let area = Rect::new(0.0, TOP_STRIP, width, height - TOP_STRIP);
        camera.center_on(Rect::new(x, y, 0.0, 0.0), area);
        Some(camera)
    }

    fn map_mouse_down(&mut self, at: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let Some((_, map)) = self.map(window) else {
            return;
        };
        self.map_drag = Some(MapDrag {
            map,
            start: at,
            moved: false,
        });
        if let Some(camera) = self.camera_from_map(at, window) {
            self.glide_to(camera, cx);
        }
    }

    fn move_map(&mut self, event: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.map_drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released outside the window.
            self.map_drag = None;
            return cx.notify();
        }
        let delta = event.position - drag.start;
        drag.moved |= f32::from(delta.x).hypot(f32::from(delta.y)) >= DRAG_THRESHOLD;
        if drag.moved
            && let Some(camera) = self.camera_from_map(event.position, window)
        {
            self.stop_glide();
            self.document.camera = camera;
            self.changed(cx);
        }
    }

    fn drop_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        if !drag.moved {
            // A plain click on one of several selected units selects just that one.
            if self.picked.contains(&drag.id) {
                self.select_unit(drag.id, window, cx);
            }
            return;
        }
        let mut before = self.document.items.clone();
        restore(&mut before, &drag);
        if drag.resize.is_some() {
            // During an edit, the end of it takes care of these.
            if !self.editing && before != self.document.items {
                self.settle(drag.id);
                self.checkpoint(before);
            }
            return self.changed(cx);
        }
        let (moving, others): (Vec<Unit>, Vec<Unit>) = units(&self.document.items)
            .into_iter()
            .partition(|unit| unit.ids.iter().any(|id| drag.origin(*id).is_some()));
        let rects = |units: Vec<Unit>| units.iter().map(|unit| unit.rect).collect::<Vec<_>>();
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
        if self.selected != Some(id) && !self.picked.contains(&id) {
            self.select_unit(id, window, cx);
        }
        if self.picked.contains(&id) {
            let picked: Vec<Unit> = units(&self.document.items)
                .into_iter()
                .filter(|unit| unit.ids.iter().any(|id| self.picked.contains(id)))
                .collect();
            let mut menu = NativeMenu::new();
            if picked.len() > 1 {
                menu = menu.menu("Group (⌘G)", Box::new(GroupItems));
            }
            if picked.iter().any(|unit| unit.group.is_some()) {
                menu = menu.menu("Ungroup (⇧⌘G)", Box::new(UngroupItems));
            }
            return menu
                .separator()
                .menu(
                    format!("Delete {} Objects", self.picked.len()),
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

    fn render_item(
        &self,
        item: &Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = item.id;
        let zoom = self.shown.zoom;
        let rect = self.rect_on_screen(item);
        let selected = self.selected == Some(id);
        let grouped = self.picked.contains(&id);
        let editing = selected && self.editing;
        let dragging = self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.moved && drag.origin(id).is_some());

        let content = match &item.kind {
            Kind::Text { text, spans } => {
                let lines = break_lines(text, spans, wrap_width(item.size), window, cx);
                self.render_text(lines, item.rect.w, selected, editing, cx)
            }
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
                            img(self.picture(folder, window, cx))
                                .debug_selector(|| "picture".into())
                                // Not `h_full`: the width follows only a height in pixels, and
                                // otherwise stays that of the thumbnail.
                                .h(px(height))
                                .max_w_full()
                                .object_fit(ObjectFit::Contain)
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
        lines: RichText,
        width: f32,
        selected: bool,
        editing: bool,
        cx: &App,
    ) -> gpui_kit::AnyElement {
        let zoom = self.shown.zoom;
        // Offsets make up for the 1px border around the object.
        let (left, top) = (TEXT_PADDING.0 * zoom - 1.0, TEXT_PADDING.1 * zoom - 1.0);
        let runs = text_runs(&lines.text, &lines.spans, cx);
        let label = div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .whitespace_nowrap()
            .text_size(px(FONT_SIZE * zoom))
            .line_height(px(LINE_HEIGHT * zoom))
            .child(StyledText::new(lines.text).with_runs(runs));
        // Until it is used, the editor of a selected text only takes keys. It waits out of
        // sight so that clicks reach the object.
        let aside = if editing { 0.0 } else { HIDDEN_EDITOR_OFFSET };
        // The editor breaks lines itself, so it gets a little room for rounding. It pads its text
        // by 4px on each side, and wraps it 10px before the right one.
        let inner = (width - 2.0 * TEXT_PADDING.0 - TEXT_SLACK) * zoom;
        let width = inner + (TEXT_SLACK * zoom).max(3.0);
        let editor = selected.then(|| {
            div()
                .absolute()
                .left(px(left - 4.0 - aside))
                .top(px(top))
                .w(px(width + 18.0))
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

    /// The frames that show which objects are grouped. They stand for the whole group.
    fn render_groups(&self, window: &Window, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        let (width, height) = viewport(window);
        let screen = Rect::new(0.0, 0.0, width, height);
        let margin = GROUP_MARGIN * self.shown.zoom;
        units(&self.document.items)
            .into_iter()
            .filter_map(|unit| {
                let (group, id) = (unit.group?, *unit.ids.first()?);
                let rect = unit
                    .ids
                    .iter()
                    .filter_map(|id| self.item(*id))
                    .map(|item| self.rect_on_screen(item))
                    .reduce(Rect::union)?;
                let rect = Rect::new(
                    rect.x - margin,
                    rect.y - margin,
                    rect.w + 2.0 * margin,
                    rect.h + 2.0 * margin,
                );
                let picked = self.picked.contains(&id);
                let color = if picked { ACCENT_COLOR } else { MUTED_COLOR };
                rect.intersects(&screen).then(|| {
                    div()
                        .id(("group", group))
                        .absolute()
                        .left(px(rect.x))
                        .top(px(rect.y))
                        .w(px(rect.w))
                        .h(px(rect.h))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgba(color << 8 | if picked { 0xff } else { 0x80 }))
                        .bg(rgba(color << 8 | 0x14))
                        .cursor(CursorStyle::PointingHand)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |board, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if adds(&event.modifiers) {
                                    board.toggle(id, window, cx);
                                } else {
                                    board.pick(id, event.position, window, cx);
                                }
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |board, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                board.item_menu(id, event.position, window, cx);
                            }),
                        )
                        .into_any_element()
                })
            })
            .collect()
    }

    /// The sides and corners of the selected object, to resize it.
    fn render_handles(&self, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        let Some(item) = self.selected_item() else {
            return Vec::new();
        };
        let id = item.id;
        let rect = self.rect_on_screen(item);
        // On a tiny object they would leave nothing to click on.
        if rect.w.min(rect.h) < 2.0 * CORNER {
            return Vec::new();
        }
        let (thickness, outside) = HANDLE;
        // Where a handle starts and how long it is, on one axis.
        let along = |start: f32, length: f32, low: bool, high: bool| match (low, high) {
            (true, _) => (start - outside, thickness),
            (_, true) => (start + length + outside - thickness, thickness),
            _ => (start, length),
        };
        // The corners come last, on top of the sides.
        [
            (true, false, false, false),
            (false, true, false, false),
            (false, false, true, false),
            (false, false, false, true),
            (true, false, true, false),
            (false, true, true, false),
            (true, false, false, true),
            (false, true, false, true),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (left, right, top, bottom))| {
            let edges = Edges {
                left,
                right,
                top,
                bottom,
            };
            let (x, w) = along(rect.x, rect.w, left, right);
            let (y, h) = along(rect.y, rect.h, top, bottom);
            let corner = (left || right) && (top || bottom);
            let cursor = match (left || right, top || bottom) {
                (true, true) if left == top => CursorStyle::ResizeUpLeftDownRight,
                (true, true) => CursorStyle::ResizeUpRightDownLeft,
                (true, false) => CursorStyle::ResizeLeftRight,
                _ => CursorStyle::ResizeUpDown,
            };
            div()
                .id(("handle", index))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .when(corner, |this| {
                    this.rounded(px(2.0))
                        .border_1()
                        .border_color(rgb(ACCENT_COLOR))
                        .bg(rgb(BACKGROUND_COLOR))
                })
                .cursor(cursor)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |board, event, window, cx| {
                        cx.stop_propagation();
                        board.handle_mouse_down(id, edges, event, window, cx);
                    }),
                )
                .into_any_element()
        })
        .collect()
    }

    fn render_map(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (place, map) = self.map(window)?;
        let view = map.to_screen(self.view(window));
        let items: Vec<(Rect, u32)> = self
            .document
            .items
            .iter()
            .map(|item| {
                let chosen = self.selected == Some(item.id) || self.picked.contains(&item.id);
                let color = if chosen { ACCENT_COLOR } else { MUTED_COLOR };
                (map.to_screen(item.rect), color)
            })
            .collect();
        let drawing = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (rect, color) in items {
                    // Far away objects stay visible as dots.
                    let size = size(px(rect.w.max(2.0)), px(rect.h.max(2.0)));
                    let origin = bounds.origin + point(px(rect.x), px(rect.y));
                    window.paint_quad(fill(Bounds::new(origin, size), rgb(color)));
                }
            },
        );
        Some(
            div()
                .id("minimap")
                .absolute()
                .left(px(place.x))
                .top(px(place.y))
                .w(px(place.w))
                .h(px(place.h))
                .overflow_hidden()
                .rounded(px(6.0))
                .border_1()
                .border_color(rgba(0xffffff24))
                .bg(rgba(BACKGROUND_COLOR << 8 | 0xd8))
                .opacity(if self.map_drag.is_some() {
                    1.0
                } else {
                    MAP_OPACITY
                })
                .hover(|style| style.opacity(1.0))
                .occlude()
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|board, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        board.map_mouse_down(event.position, window, cx);
                    }),
                )
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                // The board does not see the pointer here, not even during a drag.
                .on_mouse_move(
                    cx.listener(|board, event, window, cx| board.mouse_move(event, window, cx)),
                )
                .on_scroll(cx.listener(|board, event, _, cx| board.scroll(event, cx)))
                .child(drawing.absolute().size_full())
                .child(
                    div()
                        .absolute()
                        .left(px(view.x))
                        .top(px(view.y))
                        .w(px(view.w))
                        .h(px(view.h))
                        .rounded(px(2.0))
                        .border_1()
                        .border_color(rgb(ACCENT_COLOR))
                        .bg(rgba(ACCENT_COLOR << 8 | 0x1a)),
                ),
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
            .map(|item| self.render_item(item, window, cx).into_any_element())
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
            .on_action(cx.listener(|board, _: &GroupItems, _, cx| board.join(cx)))
            .on_action(cx.listener(|board, _: &UngroupItems, _, cx| board.split(cx)))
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
            .on_action(
                cx.listener(|board, Format(transform): &Format, window, cx| {
                    board.transform(*transform, window, cx)
                }),
            )
            .capture_any_mouse_down(
                cx.listener(|board, event, window, cx| board.mouse_pressed(event, window, cx)),
            )
            .capture_mouse_pressure(cx.listener(|board, event, _, cx| board.force_click(event, cx)))
            .capture_any_mouse_up(cx.listener(|board, event: &MouseUpEvent, window, cx| {
                board.open_forced_menu(event.position, window, cx)
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|board, event: &MouseDownEvent, window, cx| {
                    // Otherwise GPUI gives the focus to the board and takes it from the editor.
                    window.prevent_default();
                    if event.click_count == 2 {
                        board.new_text(event.position, window, cx);
                    } else if adds(&event.modifiers) {
                        board.finish_edit(window, cx);
                        let base = board.selected_units();
                        board.start_marquee(event.position, base);
                    } else {
                        board.select(None, window, cx);
                        board.start_marquee(event.position, Vec::new());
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
            // Not `on_pinch`: it ignores the gesture after a key press until the pointer moves.
            .capture_pinch(cx.listener(|board, event: &PinchEvent, _, cx| {
                let anchor = (event.position.x.into(), event.position.y.into());
                board.zoom(anchor, 1.0 + event.delta, cx);
            }))
            .children(waiting_editor)
            .children(self.render_groups(window, cx))
            .children(items)
            .children(self.render_handles(cx))
            .children(self.render_details(window))
            .children(self.render_marquee())
            .children(self.render_map(window, cx))
            .child(self.render_top_strip(cx))
            .children(self.render_status())
    }
}

/// Whether a click with these keys adds to the selection.
fn adds(modifiers: &Modifiers) -> bool {
    modifiers.shift || modifiers.platform
}

/// The menu for a highlighted part of a text.
fn format_menu(text: &RichText, range: Range<usize>) -> NativeMenu {
    let groups: [&[(&str, Transform)]; 4] = [
        &[
            ("Bold", Transform::Bold),
            ("Italic", Transform::Italic),
            ("Underline", Transform::Underline),
            ("Strikethrough", Transform::Strikethrough),
            ("Code", Transform::Code),
        ],
        &[
            ("Bullet List", Transform::Bullets),
            ("Numbered List", Transform::Numbers),
        ],
        &[
            ("UPPERCASE", Transform::Uppercase),
            ("lowercase", Transform::Lowercase),
            ("Capitalize", Transform::Capitalize),
        ],
        &[("Clear Formatting", Transform::Clear)],
    ];
    let mut menu = NativeMenu::new();
    for (index, group) in groups.into_iter().enumerate() {
        if index > 0 {
            menu = menu.separator();
        }
        for (label, transform) in group {
            let checked = text.has(range.clone(), *transform);
            menu = menu.menu_with_check(*label, checked, Box::new(Format(*transform)));
        }
    }
    menu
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
    // Larger than shown at first, so that it stays sharp when the object is enlarged.
    let size = (2.0 * THUMBNAIL.0, 2.0 * THUMBNAIL.1);
    let written =
        native::write_thumbnail(store.file(&folder, &name), thumbnail.clone(), size).await;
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

async fn write_large_thumbnail(store: &Store, folder: &str, name: &str) -> Result<()> {
    let target = store.large_thumbnail(folder);
    if target.exists() {
        return Ok(());
    }
    // Renamed when complete, as the app may quit while it is written.
    let partial = target.with_extension("partial.png");
    let size = (LARGE_THUMBNAIL, LARGE_THUMBNAIL);
    native::write_thumbnail(store.file(folder, name), partial.clone(), size).await?;
    std::fs::rename(partial, target)?;
    Ok(())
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

/// Puts the dragged objects back as they were.
fn restore(items: &mut [Item], drag: &Drag) {
    for item in items {
        if let Some(origin) = drag.origin(item.id) {
            item.rect = origin;
            if let Some(resize) = &drag.resize {
                item.size = resize.size;
            }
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
        background_color: background
            .map(rgb)
            .or(style.code.then(|| rgba(0xffffff20)))
            .map(Into::into),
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

fn text_runs(text: &str, spans: &[Span], cx: &App) -> Vec<TextRun> {
    let style = TextStyle {
        color: rgb(TEXT_COLOR).into(),
        font_family: cx.theme().font_family.clone(),
        ..Default::default()
    };
    let mut runs: Vec<TextRun> = Vec::new();
    let mut end = 0;
    for span in spans {
        runs.push(style.to_run(span.start - end));
        let mut look = style.clone().highlight(highlight(&span.style));
        if span.style.code {
            look.font_family = CODE_FONT.into();
        }
        runs.push(look.to_run(span.end - span.start));
        end = span.end;
    }
    runs.push(style.to_run(text.len() - end));
    runs.retain(|run| run.len > 0);
    runs
}

/// Lays text out at 100% zoom, in lines up to `wrap` wide. One entry per line of `text`.
fn shape(text: &str, spans: &[Span], wrap: f32, window: &Window, cx: &App) -> Vec<WrappedLine> {
    window
        .text_system()
        .shape_text(
            SharedString::from(text.to_owned()),
            px(FONT_SIZE),
            &text_runs(text, spans, cx),
            Some(px(wrap)),
            None,
        )
        .map(|lines| lines.into_vec())
        .unwrap_or_default()
}

/// The text with a line break wherever `shape` wraps it. Letters do not get wider evenly with the
/// zoom, so this keeps the lines the same, and inside the measured size, at any zoom.
fn break_lines(text: &str, spans: &[Span], wrap: f32, window: &Window, cx: &App) -> RichText {
    let mut breaks = Vec::new();
    let mut start = 0;
    for line in shape(text, spans, wrap, window, cx) {
        for wrapped in line.wrap_boundaries() {
            // The first glyph after the break.
            breaks.push(start + line.runs()[wrapped.run_ix].glyphs[wrapped.glyph_ix].index);
        }
        start += line.len() + 1;
    }
    let mut broken = RichText {
        text: text.to_owned(),
        spans: spans.to_vec(),
    };
    for at in breaks.into_iter().rev() {
        broken.text.insert(at, '\n');
        for span in &mut broken.spans {
            span.start += usize::from(span.start >= at);
            span.end += usize::from(span.end > at);
        }
    }
    broken
}

/// The width of the lines of a text object with this `Item::size`.
fn wrap_width(size: Option<(f32, f32)>) -> f32 {
    size.map_or(TEXT_WIDTH, |(width, _)| {
        (width - 2.0 * TEXT_PADDING.0 - TEXT_SLACK).max(MIN_TEXT_WIDTH)
    })
}

/// The size of a text object, given its `Item::size`.
fn text_size(
    text: &str,
    spans: &[Span],
    wanted: Option<(f32, f32)>,
    window: &Window,
    cx: &App,
) -> (f32, f32) {
    let needed = measure(text, spans, wrap_width(wanted), window, cx);
    wanted.map_or(needed, |(width, height)| (width, height.max(needed.1)))
}

fn measure(text: &str, spans: &[Span], wrap: f32, window: &Window, cx: &App) -> (f32, f32) {
    let (mut width, mut height) = (0f32, 0f32);
    for line in shape(text, spans, wrap, window, cx) {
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
fn index_at(
    text: &str,
    spans: &[Span],
    (x, y): (f32, f32),
    wrap: f32,
    window: &Window,
    cx: &App,
) -> usize {
    let mut top = 0.0;
    let mut start = 0;
    for line in shape(text, spans, wrap, window, cx) {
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

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, VisualTestContext};

    use super::*;

    /// An open board with a text at each of these places, at 100% zoom.
    fn board<'a>(
        texts: &[(&str, f32, f32)],
        cx: &'a mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<Board>, &'a mut VisualTestContext) {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().into()).unwrap();
        let items = texts.iter().enumerate().map(|(index, (text, x, y))| Item {
            id: index as u64 + 1,
            kind: Kind::Text {
                text: text.to_string(),
                spans: Vec::new(),
            },
            rect: Rect::new(*x, *y, 100.0, 32.0),
            added_at: 0,
            size: None,
            group: None,
        });
        let document = Document {
            items: items.collect(),
            ..Document::default()
        };
        cx.update(gpui_kit::init);
        let (board, cx) =
            cx.add_window_view(|window, cx| Board::new(store, document, |_| (), window, cx));
        let weak = board.downgrade();
        cx.update(|_, cx| {
            cx.intercept_keystrokes(move |event, window, cx| {
                let handled = weak.update(cx, |board, cx| {
                    board.handle_key(&event.keystroke, window, cx)
                });
                if handled.unwrap_or(false) {
                    cx.stop_propagation();
                }
            })
            .detach();
        });
        cx.simulate_resize(size(px(1000.0), px(700.0)));
        cx.run_until_parked();
        (folder, board, cx)
    }

    fn rect(board: &Entity<Board>, id: u64, cx: &VisualTestContext) -> Rect {
        board.read_with(cx, |board, _| board.item(id).unwrap().rect)
    }

    fn rich(board: &Entity<Board>, id: u64, cx: &VisualTestContext) -> RichText {
        board.read_with(cx, |board, _| rich_text(board.item(id).unwrap()).unwrap())
    }

    fn drag(from: (f32, f32), to: (f32, f32), cx: &mut VisualTestContext) {
        let at = |(x, y): (f32, f32)| point(px(x), px(y));
        let left = MouseButton::Left;
        cx.simulate_mouse_move(at(from), None, Modifiers::none());
        cx.simulate_mouse_down(at(from), left, Modifiers::none());
        cx.simulate_mouse_move(at(to), left, Modifiers::none());
        cx.simulate_mouse_up(at(to), left, Modifiers::none());
    }

    fn click(x: f32, y: f32, cx: &mut VisualTestContext) {
        cx.simulate_click(point(px(x), px(y)), Modifiers::none());
    }

    #[gpui_kit::test]
    fn objects_are_picked_one_by_one(cx: &mut TestAppContext) {
        let texts = [
            ("one", 100.0, 100.0),
            ("two", 100.0, 300.0),
            ("three", 100.0, 200.0),
            ("four", 400.0, 100.0),
        ];
        let (_folder, board, cx) = board(&texts, cx);
        let picked = |cx: &VisualTestContext| {
            board.read_with(cx, |board, _| {
                let mut ids = board.selected_units();
                ids.sort();
                (ids, board.selected)
            })
        };
        let with = |keys, x, y, cx: &mut VisualTestContext| {
            cx.simulate_click(point(px(x), px(y)), keys);
        };
        click(110.0, 110.0, cx);
        with(Modifiers::shift(), 110.0, 310.0, cx);
        assert_eq!(picked(cx), (vec![1, 2], None));
        with(Modifiers::command(), 110.0, 210.0, cx);
        assert_eq!(picked(cx), (vec![1, 2, 3], None));
        with(Modifiers::shift(), 110.0, 310.0, cx);
        assert_eq!(picked(cx), (vec![1, 3], None));
        // A click that misses keeps them.
        with(Modifiers::shift(), 700.0, 500.0, cx);
        assert_eq!(picked(cx), (vec![1, 3], None));

        // A group is added and taken out as one.
        cx.simulate_keystrokes("cmd-g");
        click(410.0, 110.0, cx);
        with(Modifiers::shift(), 110.0, 110.0, cx);
        assert_eq!(picked(cx), (vec![1, 3, 4], None));
        with(Modifiers::shift(), 110.0, 210.0, cx);
        assert_eq!(picked(cx), (vec![4], Some(4)));

        // A rectangle adds to the selected object, and leaves its text alone.
        let at = |x, y| point(px(x), px(y));
        cx.simulate_mouse_down(at(600.0, 600.0), MouseButton::Left, Modifiers::shift());
        cx.simulate_mouse_move(at(90.0, 180.0), MouseButton::Left, Modifiers::shift());
        cx.simulate_mouse_up(at(90.0, 180.0), MouseButton::Left, Modifiers::shift());
        assert_eq!(picked(cx), (vec![1, 2, 3, 4], None));
        assert_eq!(
            board.read_with(cx, |board, _| board.document.items.len()),
            4
        );
    }

    #[gpui_kit::test]
    fn highlighted_text_is_transformed(cx: &mut TestAppContext) {
        let (_folder, board, cx) = board(&[("one two", 100.0, 100.0)], cx);
        click(110.0, 110.0, cx);
        cx.simulate_keystrokes("enter");
        let highlight = |cx: &VisualTestContext| {
            board.read_with(cx, |board, cx| board.editor.read(cx).selected_range())
        };
        board.update(cx, |board, cx| {
            board
                .editor
                .update(cx, |editor, cx| editor.set_selected_range(0..3, cx))
        });
        cx.run_until_parked();

        // The press clears the highlight, and the force click brings it back.
        let spot = point(px(115.0), px(115.0));
        cx.simulate_mouse_move(spot, None, Modifiers::none());
        cx.simulate_mouse_down(spot, MouseButton::Left, Modifiers::none());
        assert!(highlight(cx).is_empty());
        cx.simulate_event(MousePressureEvent {
            pressure: 1.0,
            stage: PressureStage::Force,
            modifiers: Modifiers::none(),
            position: spot,
        });
        assert_eq!(highlight(cx), 0..3);
        // A real menu cannot open in a test.
        let forced = board.update(cx, |board, _| board.forced.take());
        assert_eq!(forced, Some(0..3));
        cx.simulate_mouse_up(spot, MouseButton::Left, Modifiers::none());

        cx.dispatch_action(Format(Transform::Bold));
        assert!(rich(&board, 1, cx).has(0..3, Transform::Bold));
        cx.dispatch_action(Format(Transform::Uppercase));
        assert_eq!(rich(&board, 1, cx).text, "ONE two");
        assert_eq!(highlight(cx), 0..3);

        cx.simulate_keystrokes("cmd-z");
        let text = rich(&board, 1, cx);
        assert_eq!(text.text, "one two");
        assert!(text.has(0..3, Transform::Bold));
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(rich(&board, 1, cx), RichText::plain("one two"));
        cx.simulate_keystrokes("shift-cmd-z");
        assert!(rich(&board, 1, cx).has(0..3, Transform::Bold));
        cx.simulate_keystrokes("shift-cmd-z");
        let text = rich(&board, 1, cx);
        assert_eq!(text.text, "ONE two");
        assert!(text.has(0..3, Transform::Bold));
    }

    #[gpui_kit::test]
    fn right_clicking_highlighted_text_keeps_the_edit(cx: &mut TestAppContext) {
        let (_folder, board, cx) = board(&[("one two", 100.0, 100.0)], cx);
        click(110.0, 110.0, cx);
        cx.simulate_keystrokes("enter");
        board.update(cx, |board, cx| {
            board
                .editor
                .update(cx, |editor, cx| editor.set_selected_range(0..3, cx))
        });
        cx.run_until_parked();

        let spot = point(px(115.0), px(115.0));
        cx.simulate_mouse_move(spot, None, Modifiers::none());
        cx.simulate_mouse_down(spot, MouseButton::Right, Modifiers::none());
        // A real menu cannot open in a test, so the release must find nothing to open.
        let (editing, highlight, forced) = board.update(cx, |board, cx| {
            let highlight = board.editor.read(cx).selected_range();
            (board.editing, highlight, board.forced.take())
        });
        assert!(editing);
        assert_eq!(highlight, 0..3);
        assert_eq!(forced, Some(0..3));
        cx.simulate_mouse_up(spot, MouseButton::Right, Modifiers::none());
    }

    #[gpui_kit::test]
    fn pinching_zooms_right_after_a_key_press(cx: &mut TestAppContext) {
        let (_folder, board, cx) = board(&[("one", 100.0, 100.0)], cx);
        cx.simulate_mouse_move(point(px(300.0), px(300.0)), None, Modifiers::none());
        cx.simulate_keystrokes("escape");
        let before = board.read_with(cx, |board, _| board.document.camera.zoom);
        cx.simulate_event(PinchEvent {
            position: point(px(300.0), px(300.0)),
            delta: 0.5,
            modifiers: Modifiers::none(),
            phase: gpui_kit::TouchPhase::Moved,
        });
        let after = board.read_with(cx, |board, _| board.document.camera.zoom);
        assert!((after / before - 1.5).abs() < 0.01, "{before} to {after}");
    }

    #[gpui_kit::test]
    fn a_picture_grows_with_its_object(cx: &mut TestAppContext) {
        const PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x04\x00\x00\x00\x02\x08\x00\x00\x00\x00\x5a\xc3\x22\xbf\x00\x00\x00\x0e\x49\x44\x41\x54\x78\xda\x63\x68\x00\x02\x06\x10\x01\x00\x14\x0a\x04\x01\xf5\xe6\xcd\x91\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
        let (_folder, board, cx) = board(&[], cx);
        board.update(cx, |board, cx| {
            std::fs::create_dir_all(board.store.folder("a")).unwrap();
            // 4 by 2 pixels.
            std::fs::write(board.store.thumbnail("a"), PNG).unwrap();
            board.document.items.push(Item {
                id: 1,
                kind: Kind::File {
                    folder: "a".into(),
                    name: "a.png".into(),
                    thumbnail: true,
                },
                rect: Rect::new(100.0, 100.0, 100.0, 50.0 + CAPTION_HEIGHT),
                added_at: 0,
                size: None,
                group: None,
            });
            cx.notify();
        });
        for (w, h) in [(100.0, 50.0), (200.0, 100.0)] {
            board.update(cx, |board, cx| {
                board.item_mut(1).unwrap().rect.w = w;
                board.item_mut(1).unwrap().rect.h = h + CAPTION_HEIGHT;
                cx.notify();
            });
            cx.run_until_parked();
            let shown = cx.debug_bounds("picture").unwrap().size;
            let (shown_w, shown_h) = (f32::from(shown.width), f32::from(shown.height));
            // The border of the object takes a little of the width.
            assert!((shown_w - w).abs() <= 2.0, "{shown_w} for {w}");
            assert!((shown_h - h).abs() <= 2.0, "{shown_h} for {h}");
        }
    }

    #[gpui_kit::test]
    fn undo_keeps_the_order_of_typing_and_formatting(cx: &mut TestAppContext) {
        let (_folder, board, cx) = board(&[("one two", 100.0, 100.0)], cx);
        click(110.0, 110.0, cx);
        cx.simulate_keystrokes("enter");
        let caret = |range: Range<usize>, cx: &mut VisualTestContext| {
            board.update(cx, |board, cx| {
                board
                    .editor
                    .update(cx, |editor, cx| editor.set_selected_range(range, cx))
            });
        };
        let state = |cx: &VisualTestContext| {
            let text = rich(&board, 1, cx);
            let bold = text.has(0..3, Transform::Bold);
            (text.text, bold)
        };
        let is = |text: &str, bold| (text.to_string(), bold);
        caret(0..3, cx);
        cx.dispatch_action(Format(Transform::Bold));
        caret(7..7, cx);
        cx.simulate_input("xy");
        cx.simulate_keystrokes("backspace backspace");
        assert_eq!(state(cx), is("one two", true));

        // The editor joins the two letters, and the two deletions, in one step each.
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(state(cx), is("one twoxy", true));
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(state(cx), is("one two", true));
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(state(cx), is("one two", false));
        cx.simulate_keystrokes("shift-cmd-z");
        assert_eq!(state(cx), is("one two", true));
        cx.simulate_keystrokes("shift-cmd-z");
        assert_eq!(state(cx), is("one twoxy", true));

        // Deleting after undoing the formatting leaves nothing of it to redo.
        cx.simulate_keystrokes("cmd-z cmd-z backspace cmd-z");
        assert_eq!(state(cx), is("one two", false));
        cx.simulate_keystrokes("shift-cmd-z");
        assert_eq!(state(cx), is("one tw", false));
    }

    #[gpui_kit::test]
    fn lists_carry_on_while_typing(cx: &mut TestAppContext) {
        let (_folder, board, cx) = board(&[("x", 100.0, 100.0)], cx);
        click(110.0, 110.0, cx);
        cx.simulate_keystrokes("enter enter");
        cx.simulate_input("- a");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("b");
        cx.simulate_keystrokes("enter enter");
        cx.simulate_input("1. c");
        cx.simulate_keystrokes("enter");
        assert_eq!(rich(&board, 1, cx).text, "x\n• a\n• b\n1. c\n2. ");
        // Undo leaves just the new line, and the edit ends without an empty item.
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(rich(&board, 1, cx).text, "x\n• a\n• b\n1. c\n");
        cx.simulate_keystrokes("shift-cmd-z cmd-enter");
        assert_eq!(rich(&board, 1, cx).text, "x\n• a\n• b\n1. c");
    }

    #[gpui_kit::test]
    fn a_double_tap_zooms_in_and_moves_nothing(cx: &mut TestAppContext) {
        let (_folder, board, cx) = board(&[("one", 100.0, 100.0), ("two", 600.0, 500.0)], cx);
        let before = (rect(&board, 1, cx), rect(&board, 2, cx));
        let mut tap = |at| {
            cx.update(|window, cx| {
                board.update(cx, |board, cx| {
                    board.handle_event(Event::DoubleTap(at), window, cx)
                })
            });
            board.read_with(cx, |board, _| {
                (board.document.camera, board.item(1).unwrap().rect)
            })
        };
        let (camera, one) = tap((110.0, 110.0));
        assert!(camera.zoom > 1.5);
        let shown = camera.to_screen(one);
        assert!((shown.x + shown.w / 2.0 - 500.0).abs() < 1.0);
        let center = (shown.x + shown.w / 2.0, shown.y + shown.h / 2.0);
        let (camera, _) = tap(center);
        assert!(camera.zoom <= 1.0);
        assert_eq!(before, (rect(&board, 1, cx), rect(&board, 2, cx)));
    }

    #[gpui_kit::test]
    fn a_group_acts_as_one_object(cx: &mut TestAppContext) {
        let texts = [
            ("one", 100.0, 100.0),
            ("two", 100.0, 200.0),
            ("three", 500.0, 100.0),
        ];
        let (_folder, board, cx) = board(&texts, cx);
        drag((60.0, 60.0), (240.0, 260.0), cx);
        cx.simulate_keystrokes("cmd-g");
        click(800.0, 400.0, cx);
        assert!(board.read_with(cx, |board, _| board.picked.is_empty()));

        drag((110.0, 110.0), (160.0, 310.0), cx);
        assert_eq!(rect(&board, 1, cx), Rect::new(150.0, 300.0, 100.0, 32.0));
        assert_eq!(rect(&board, 2, cx), Rect::new(150.0, 400.0, 100.0, 32.0));
        assert_eq!(rect(&board, 3, cx), Rect::new(500.0, 100.0, 100.0, 32.0));

        // The space between them belongs to the group too.
        click(800.0, 400.0, cx);
        click(200.0, 360.0, cx);
        assert_eq!(board.read_with(cx, |board, _| board.picked.clone()), [1, 2]);

        cx.simulate_keystrokes("shift-cmd-g");
        let groups = |board: &Board, _: &App| {
            let items = board.document.items.iter();
            items.map(|item| item.group.is_some()).collect::<Vec<_>>()
        };
        assert_eq!(board.read_with(cx, groups), [false, false, false]);
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(board.read_with(cx, groups), [true, true, false]);
        click(160.0, 310.0, cx);
        cx.simulate_keystrokes("backspace");
        assert_eq!(board.read_with(cx, groups), [false]);
    }

    #[gpui_kit::test]
    fn resizing_wraps_the_text(cx: &mut TestAppContext) {
        let words = "several words that need more than one line when it is narrow";
        let (_folder, board, cx) = board(&[(words, 100.0, 100.0)], cx);
        click(110.0, 110.0, cx);
        drag((202.0, 116.0), (252.0, 116.0), cx);
        let wide = rect(&board, 1, cx);
        assert_eq!((wide.x, wide.y, wide.w), (100.0, 100.0, 150.0));
        assert!(wide.h > 32.0);

        // Pulled below what the text needs, only the width follows.
        let bottom = wide.bottom() + 2.0;
        drag((252.0, bottom), (202.0, bottom - 60.0), cx);
        let narrow = rect(&board, 1, cx);
        assert_eq!(narrow.w, 100.0);
        assert!(narrow.h > wide.h);

        // Typing keeps the width.
        cx.simulate_keystrokes("enter");
        cx.simulate_input(" and even more words");
        cx.simulate_keystrokes("cmd-enter");
        let typed = rect(&board, 1, cx);
        assert_eq!(typed.w, 100.0);
        assert!(typed.h > narrow.h);

        cx.simulate_keystrokes("cmd-z cmd-z");
        assert_eq!(rect(&board, 1, cx), wide);
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(rect(&board, 1, cx), Rect::new(100.0, 100.0, 100.0, 32.0));
    }

    #[gpui_kit::test]
    fn lines_break_where_they_were_measured(cx: &mut TestAppContext) {
        let (_folder, _board, cx) = board(&[], cx);
        let text = RichText::plain("aaaa bbbb cccc\ndddd");
        let bold = Span {
            start: 5,
            end: 14,
            style: Style {
                bold: true,
                ..Style::default()
            },
        };
        let (broken, height) = cx.update(|window, cx| {
            let one_word = measure("aaaa ", &[], TEXT_WIDTH, window, cx).0;
            // A little more, as the widths are not exact.
            let wrap = one_word - 2.0 * TEXT_PADDING.0 - TEXT_SLACK + 2.0;
            let spans = std::slice::from_ref(&bold);
            let height = measure(&text.text, spans, wrap, window, cx).1;
            (break_lines(&text.text, spans, wrap, window, cx), height)
        });
        assert_eq!(broken.text, "aaaa \nbbbb \ncccc\ndddd");
        assert_eq!((broken.spans[0].start, broken.spans[0].end), (6, 16));
        assert_eq!(height, 4.0 * LINE_HEIGHT + 2.0 * TEXT_PADDING.1);
    }

    #[gpui_kit::test]
    fn markdown_is_formatted_while_typing(cx: &mut TestAppContext) {
        let (_folder, board, cx) = board(&[("x", 100.0, 100.0)], cx);
        click(110.0, 110.0, cx);
        cx.simulate_keystrokes("enter");
        cx.simulate_input(" **bold** plain `code`");
        let text = rich(&board, 1, cx);
        assert_eq!(text.text, "x bold plain code");
        let looks: Vec<_> = text
            .spans
            .iter()
            .map(|s| (&text.text[s.start..s.end], s.style.bold, s.style.code))
            .collect();
        assert_eq!(looks, [("bold", true, false), ("code", false, true)]);
        let value = |board: &Board, cx: &App| board.editor.read(cx).value().to_string();
        assert_eq!(board.read_with(cx, value), "x bold plain code");

        // Undo brings the markers back, and does not format them again.
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(
            rich(&board, 1, cx).text,
            "x **bold** plain `code`".replace("**", "")
        );
        assert_eq!(rich(&board, 1, cx).spans.len(), 1);
    }

    #[gpui_kit::test]
    fn the_minimap_moves_the_view(cx: &mut TestAppContext) {
        let (_folder, board, cx) = board(&[("one", 100.0, 100.0), ("two", 4000.0, 3000.0)], cx);
        let target = cx.update(|window, cx| {
            let (place, map) = board.read(cx).map(window).unwrap();
            let spot = map.to_screen(Rect::new(4050.0, 3016.0, 0.0, 0.0));
            (place.x + spot.x, place.y + spot.y)
        });
        click(target.0, target.1, cx);
        let (camera, items, selected) = board.read_with(cx, |board, _| {
            let items = board.document.items.len();
            (board.document.camera, items, board.selected)
        });
        assert_eq!((camera.zoom, items, selected), (1.0, 2, None));
        let two = camera.to_screen(rect(&board, 2, cx));
        assert!(two.x > 0.0 && two.right() < 1000.0 && two.y > 0.0 && two.bottom() < 700.0);
    }
}
