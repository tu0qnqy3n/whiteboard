//! The macOS pieces GPUI does not cover: the menu bar item, Services, drops of any kind,
//! the two finger double tap, thumbnails and the pasteboard.
//!
//! AppKit calls back at arbitrary times, so nothing here touches GPUI state. Everything is
//! sent as an [`Event`] and handled by the board in its own update.

#![allow(unsafe_code)]

use std::{
    ffi::c_void,
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::NonNull,
    sync::{Mutex, OnceLock, mpsc},
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use block2::RcBlock;
use futures::channel::{
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    oneshot,
};
use gpui_kit::Window;
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class,
    ffi, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, Imp, NSObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSAttributedStringAppKitDocumentFormats, NSBackgroundColorAttributeName,
    NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSColorSpace, NSControlStateValueOn,
    NSDragOperation, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSFilePromiseReceiver, NSFloatingWindowLevel, NSFont, NSFontAttributeName,
    NSFontDescriptorSymbolicTraits, NSFontManager, NSFontTraitMask, NSForegroundColorAttributeName,
    NSImage, NSLinkAttributeName, NSMenu, NSMenuItem, NSNormalWindowLevel, NSPasteboard,
    NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeRTF,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardTypeURL,
    NSPasteboardURLReadingFileURLsOnlyKey, NSStatusBar, NSStatusItem,
    NSStrikethroughStyleAttributeName, NSUnderlineStyleAttributeName, NSVariableStatusItemLength,
    NSView, NSWindow, NSWindowButton, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSData, NSDate, NSDateFormatter, NSDateFormatterStyle,
    NSDictionary, NSError, NSMutableAttributedString, NSNumber, NSOperationQueue, NSPoint, NSRange,
    NSSize, NSString, NSURL,
};
use objc2_quick_look_thumbnailing::{
    QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes,
    QLThumbnailGenerator,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::{
    richtext::{RichText, Style},
    store::Settings,
};

/// Something to put on the board.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Text(RichText),
    Path(PathBuf),
    /// A file another app wrote for us, alone in a temporary folder we must delete.
    Temporary(PathBuf),
    Bytes {
        name: String,
        bytes: Vec<u8>,
    },
}

#[derive(Debug)]
pub enum Event {
    /// Dropped on the window, at a point measured from its top left corner.
    Drop(Vec<Content>, (f32, f32)),
    /// Another app started writing this many dropped files.
    PromisesStarted(usize),
    /// One of them arrived, sent after its `Drop`, or failed.
    PromiseEnded,
    /// Sent from the Services menu.
    Send(Vec<Content>),
    /// The global shortcut: add what is on the clipboard.
    SendClipboard,
    FitAll,
    /// Pack the objects together and show them all.
    Arrange,
    /// A two-finger double tap, at a point measured from the window's top left corner.
    DoubleTap((f32, f32)),
    ToggleWindow,
    ShowWindow,
    TogglePin,
    SetOpacity(u8),
    ToggleBlur,
    Quit,
    Failed(String),
}

static EVENTS: OnceLock<UnboundedSender<Event>> = OnceLock::new();

pub fn events() -> UnboundedReceiver<Event> {
    let (sender, receiver) = unbounded();
    if EVENTS.set(sender).is_err() {
        panic!("native::events must be called once");
    }
    receiver
}

pub fn send(event: Event) {
    if let Some(sender) = EVENTS.get() {
        // Fails only while the app is quitting and the receiver is gone.
        let _ = sender.unbounded_send(event);
    }
}

// MARK: Pasteboard

fn is_single_url(text: &str) -> bool {
    let text = text.trim();
    !text.contains(char::is_whitespace)
        && ["http://", "https://", "data:"]
            .iter()
            .any(|scheme| text.starts_with(scheme))
}

fn file_paths(pasteboard: &NSPasteboard) -> Vec<PathBuf> {
    let classes = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: the key is an immutable AppKit constant.
    let key = unsafe { NSPasteboardURLReadingFileURLsOnlyKey };
    let yes = NSNumber::new_bool(true);
    let options = NSDictionary::<NSString, AnyObject>::from_slices(&[key], &[yes.as_ref()]);
    // SAFETY: the classes conform to NSPasteboardReading and the option takes a boolean.
    let urls = unsafe { pasteboard.readObjectsForClasses_options(&classes, Some(&options)) };
    urls.iter()
        .flatten()
        .filter_map(|url| url.downcast::<NSURL>().ok()?.path())
        .map(|path| PathBuf::from(path.to_string()))
        .collect()
}

fn png_from_tiff(tiff: &NSData) -> Option<Vec<u8>> {
    let image = NSBitmapImageRep::imageRepWithData(tiff)?;
    // SAFETY: an empty property dictionary is always valid.
    let png = unsafe {
        image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    Some(png.to_vec())
}

fn image_bytes(pasteboard: &NSPasteboard) -> Option<Content> {
    for (kind, extension) in [
        ("com.compuserve.gif", "gif"),
        ("public.jpeg", "jpg"),
        ("public.png", "png"),
        ("public.heic", "heic"),
        ("org.webmproject.webp", "webp"),
    ] {
        if let Some(data) = pasteboard.dataForType(&NSString::from_str(kind)) {
            return Some(Content::Bytes {
                name: format!("Image.{extension}"),
                bytes: data.to_vec(),
            });
        }
    }
    // SAFETY: an immutable AppKit constant.
    let tiff = pasteboard.dataForType(unsafe { NSPasteboardTypeTIFF })?;
    Some(Content::Bytes {
        name: "Image.png".into(),
        bytes: png_from_tiff(&tiff)?,
    })
}

/// Files first, then images, then text. Office apps attach a picture of copied text, so an
/// image only wins when the text is missing or is just the address of that image.
fn contents(pasteboard: &NSPasteboard, keep_format: bool) -> Vec<Content> {
    let paths = file_paths(pasteboard);
    if !paths.is_empty() {
        return paths.into_iter().map(Content::Path).collect();
    }
    // SAFETY: an immutable AppKit constant.
    let text = pasteboard
        .stringForType(unsafe { NSPasteboardTypeString })
        .map(|text| text.to_string())
        .filter(|text| !text.trim().is_empty());
    if text.as_deref().is_none_or(is_single_url)
        && let Some(image) = image_bytes(pasteboard)
    {
        return vec![image];
    }
    text.map(|plain| {
        let rich = keep_format.then(|| formatted(pasteboard)).flatten();
        let rich = rich.map(|rich| rich.with_layout_of(&plain));
        Content::Text(rich.unwrap_or_else(|| RichText::plain(&plain)))
    })
    .into_iter()
    .collect()
}

pub fn clipboard() -> Vec<Content> {
    contents(&NSPasteboard::generalPasteboard(), true)
}

/// The clipboard without the formatting of its text.
pub fn clipboard_unformatted() -> Vec<Content> {
    contents(&NSPasteboard::generalPasteboard(), false)
}

/// The text on the clipboard, even if it is blank.
pub fn clipboard_text() -> Option<String> {
    // SAFETY: an immutable AppKit constant.
    let text =
        NSPasteboard::generalPasteboard().stringForType(unsafe { NSPasteboardTypeString })?;
    Some(text.to_string())
}

fn formatted(pasteboard: &NSPasteboard) -> Option<RichText> {
    let data = |kind: &str| Some(pasteboard.dataForType(&NSString::from_str(kind))?.to_vec());
    let rtf = data("public.rtf").or_else(|| rtf_from_html(data("public.html")?))?;
    read_rtf(&rtf)
}

/// AppKit's own HTML reader runs a nested event loop, which GPUI does not survive, and loads
/// pictures from the network. `textutil` reads HTML in another process and does neither.
fn rtf_from_html(html: Vec<u8>) -> Option<Vec<u8>> {
    const MAX_SIZE: usize = 4 << 20;
    const TIMEOUT: Duration = Duration::from_secs(3);
    if html.len() > MAX_SIZE {
        return None;
    }
    let mut process = Command::new("/usr/bin/textutil")
        .args(["-convert", "rtf", "-format", "html", "-noload"])
        .args(["-inputencoding", "UTF-8", "-stdin", "-stdout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .inspect_err(|error| eprintln!("whiteboard: cannot run textutil: {error}"))
        .ok()?;
    let (mut input, mut output) = (process.stdin.take()?, process.stdout.take()?);
    // A failed write shows as an unreadable result.
    thread::spawn(move || input.write_all(&html));
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut rtf = Vec::new();
        let read = output.read_to_end(&mut rtf);
        // Fails only when nobody waits any longer.
        let _ = sender.send(read.map(|_| rtf));
    });
    let rtf = receiver.recv_timeout(TIMEOUT);
    if rtf.is_err() {
        eprintln!("whiteboard: the formatting took too long to read");
        // Fails only when it has just ended by itself.
        let _ = process.kill();
    }
    process.wait().ok()?;
    rtf.ok()?.ok().filter(|rtf| !rtf.is_empty())
}

fn read_rtf(rtf: &[u8]) -> Option<RichText> {
    // SAFETY: the document attributes are optional.
    let document = unsafe {
        NSAttributedString::initWithRTF_documentAttributes(
            NSAttributedString::alloc(),
            &NSData::with_bytes(rtf),
            None,
        )
    }?;
    let text = document.string();
    let mut runs = Vec::new();
    let mut at = 0;
    while at < document.length() {
        let mut range = NSRange::new(0, 0);
        // SAFETY: `at` is inside the text and `range` outlives the call.
        let attributes = unsafe { document.attributesAtIndex_effectiveRange(at, &mut range) };
        runs.push((
            text.substringWithRange(range).to_string(),
            style(&attributes),
        ));
        at = range.end();
    }
    Some(RichText::from_runs(&runs))
}

fn style(attributes: &NSDictionary<NSString, AnyObject>) -> Style {
    let color = |key| {
        let color = attributes.objectForKey(key)?.downcast::<NSColor>().ok()?;
        let color = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
        let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
        (color.alphaComponent() > 0.0).then(|| {
            channel(color.redComponent()) << 16
                | channel(color.greenComponent()) << 8
                | channel(color.blueComponent())
        })
    };
    let is_set = |key| {
        attributes
            .objectForKey(key)
            .and_then(|value| value.downcast::<NSNumber>().ok())
            .is_some_and(|value| value.integerValue() != 0)
    };
    // SAFETY: immutable AppKit constants.
    unsafe {
        let traits = attributes
            .objectForKey(NSFontAttributeName)
            .and_then(|font| font.downcast::<NSFont>().ok())
            .map(|font| font.fontDescriptor().symbolicTraits());
        let has = |wanted| traits.is_some_and(|traits| traits.contains(wanted));
        let link = attributes
            .objectForKey(NSLinkAttributeName)
            .and_then(|link| {
                link.downcast_ref::<NSURL>()
                    .and_then(|url| url.absoluteString())
                    .or_else(|| link.downcast::<NSString>().ok())
            });
        Style {
            bold: has(NSFontDescriptorSymbolicTraits::TraitBold),
            italic: has(NSFontDescriptorSymbolicTraits::TraitItalic),
            underline: is_set(NSUnderlineStyleAttributeName),
            strikethrough: is_set(NSStrikethroughStyleAttributeName),
            // Black is what every document starts with.
            color: color(NSForegroundColorAttributeName).filter(|color| *color != 0),
            background: color(NSBackgroundColorAttributeName),
            link: link.map(|link| link.to_string()),
            code: false,
            closed: false,
        }
    }
}

fn rtf(text: &RichText) -> Option<Retained<NSData>> {
    let document = NSMutableAttributedString::from_nsstring(&NSString::from_str(&text.text));
    let utf16 = |at: usize| text.text[..at].encode_utf16().count();
    let manager = NSFontManager::sharedFontManager(MainThreadMarker::new()?);
    let font = NSFont::fontWithName_size(&NSString::from_str("Helvetica"), 12.0)?;
    let code_font = NSFont::fontWithName_size(&NSString::from_str("Menlo"), 12.0);
    let all = NSRange::new(0, document.length());
    // SAFETY: every attribute gets the type AppKit documents for it, inside the text.
    unsafe {
        document.addAttribute_value_range(NSFontAttributeName, &font, all);
        for span in &text.spans {
            let (start, end) = (utf16(span.start), utf16(span.end));
            let range = NSRange::new(start, end - start);
            let add = |key, value: &AnyObject| document.addAttribute_value_range(key, value, range);
            let style = &span.style;
            let code_font = code_font.as_ref().filter(|_| style.code);
            let mut font = code_font.unwrap_or(&font).clone();
            for (wanted, font_trait) in [
                (style.bold, NSFontTraitMask::BoldFontMask),
                (style.italic, NSFontTraitMask::ItalicFontMask),
            ] {
                if wanted {
                    font = manager.convertFont_toHaveTrait(&font, font_trait);
                }
            }
            add(NSFontAttributeName, &font);
            let single = NSNumber::new_isize(1);
            if style.underline {
                add(NSUnderlineStyleAttributeName, &single);
            }
            if style.strikethrough {
                add(NSStrikethroughStyleAttributeName, &single);
            }
            for (key, color) in [
                (NSForegroundColorAttributeName, style.color),
                (NSBackgroundColorAttributeName, style.background),
            ] {
                if let Some(color) = color {
                    let channel = |shift: u32| f64::from(color >> shift & 0xff) / 255.0;
                    let color = NSColor::colorWithSRGBRed_green_blue_alpha(
                        channel(16),
                        channel(8),
                        channel(0),
                        1.0,
                    );
                    add(key, &color);
                }
            }
            if let Some(link) = &style.link {
                add(NSLinkAttributeName, &NSString::from_str(link));
            }
        }
        document.RTFFromRange_documentAttributes(all, &NSDictionary::new())
    }
}

/// Copies the plain text, and the formatted one if there is any formatting.
pub fn copy_text(text: &RichText) -> Result<()> {
    write_text(&NSPasteboard::generalPasteboard(), text)
}

fn write_text(pasteboard: &NSPasteboard, text: &RichText) -> Result<()> {
    let formatted = (!text.spans.is_empty()).then(|| rtf(text)).flatten();
    pasteboard.clearContents();
    // SAFETY: immutable AppKit constants.
    let (string, rtf) = unsafe { (NSPasteboardTypeString, NSPasteboardTypeRTF) };
    let done = pasteboard.setString_forType(&NSString::from_str(&text.text), string)
        && formatted.is_none_or(|data| pasteboard.setData_forType(Some(&data), rtf));
    done.then_some(()).context("cannot write to the clipboard")
}

/// Copies the file itself, and its pixels too when it is an image, so it can be pasted both
/// in Finder and in a document.
pub fn copy_file(path: &Path) -> Result<()> {
    let item = NSPasteboardItem::new();
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let address = url.absoluteString().context("the file has no address")?;
    // SAFETY: immutable AppKit constants.
    let (file_url, png) = unsafe { (NSPasteboardTypeFileURL, NSPasteboardTypePNG) };
    item.setString_forType(&address, file_url);
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    if extension.as_deref().is_some_and(|e| ["png", "jpg", "jpeg", "tiff", "webp"].contains(&e))
        && let Some(image) = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&fs::read(path)?))
        // SAFETY: an empty property dictionary is always valid.
        && let Some(data) = unsafe {
            image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
        }
    {
        item.setData_forType(&data, png);
    }
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    let objects =
        NSArray::from_retained_slice(&[objc2::runtime::ProtocolObject::from_retained(item)]);
    pasteboard
        .writeObjects(&objects)
        .then_some(())
        .context("cannot write to the clipboard")
}

// MARK: Window

pub fn ns_window(window: &Window) -> Result<Retained<NSWindow>> {
    let handle = HasWindowHandle::window_handle(window).map_err(|e| anyhow!("{e}"))?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        anyhow::bail!("not an AppKit window");
    };
    // SAFETY: GPUI keeps the view alive while `window` is borrowed, on the main thread.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window().context("the view has no window")
}

pub fn set_pinned(window: &NSWindow, pinned: bool) {
    window.setLevel(if pinned {
        NSFloatingWindowLevel
    } else {
        NSNormalWindowLevel
    });
}

pub fn show(window: &NSWindow) {
    window.makeKeyAndOrderFront(None);
}

pub fn toggle(window: &NSWindow, pinned: bool) {
    // An unpinned window may be behind others: bring it forward rather than hide it.
    if is_seen(window, pinned) {
        window.orderOut(None);
    } else {
        show(window);
    }
}

/// Whether the user can be expected to see the window: a pinned one is never covered, others
/// count only while in use.
pub fn is_seen(window: &NSWindow, pinned: bool) -> bool {
    window.isVisible() && (pinned || window.isKeyWindow())
}

/// The user asked macOS for less animation.
pub fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

pub fn set_up_window(window: &NSWindow, settings: Settings) -> Result<()> {
    for button in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(button) = window.standardWindowButton(button) {
            button.setHidden(true);
        }
    }
    window.setHidesOnDeactivate(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    set_pinned(window, settings.pinned);
    accept_drops(window)?;
    watch_double_tap();
    Ok(())
}

// MARK: Drops

/// GPUI only accepts files, so its handlers on the window class are replaced by ours.
fn accept_drops(window: &NSWindow) -> Result<()> {
    let class = AnyClass::get(c"GPUIPanel").context("GPUI's window class was renamed")?;
    type Entered = extern "C-unwind" fn(&NSWindow, Sel, &AnyObject) -> NSDragOperation;
    type Ended = extern "C-unwind" fn(&NSWindow, Sel, *mut AnyObject);
    type Perform = extern "C-unwind" fn(&NSWindow, Sel, &AnyObject) -> Bool;
    // SAFETY: each function has the signature of the NSDraggingDestination method it
    // replaces, which is also what the type encodings say (`Q@:@`, `v@:@`, `B@:@`).
    unsafe {
        let entered = std::mem::transmute::<Entered, Imp>(dragging);
        let ended = std::mem::transmute::<Ended, Imp>(dragging_ended);
        let perform = std::mem::transmute::<Perform, Imp>(perform_drop);
        for (selector, imp, types) in [
            (sel!(draggingEntered:), entered, c"Q@:@"),
            (sel!(draggingUpdated:), entered, c"Q@:@"),
            (sel!(draggingExited:), ended, c"v@:@"),
            (sel!(concludeDragOperation:), ended, c"v@:@"),
            (sel!(performDragOperation:), perform, c"B@:@"),
        ] {
            ffi::class_replaceMethod(
                std::ptr::from_ref(class).cast_mut(),
                selector,
                imp,
                types.as_ptr(),
            );
        }
    }
    // SAFETY: immutable AppKit constants.
    let mut types = unsafe {
        vec![
            NSPasteboardTypeFileURL.retain(),
            NSPasteboardTypeString.retain(),
            NSPasteboardTypeURL.retain(),
            NSPasteboardTypePNG.retain(),
            NSPasteboardTypeTIFF.retain(),
        ]
    };
    types.extend(NSFilePromiseReceiver::readableDraggedTypes().iter());
    window.registerForDraggedTypes(&NSArray::from_retained_slice(&types));
    Ok(())
}

extern "C-unwind" fn dragging(_: &NSWindow, _: Sel, _: &AnyObject) -> NSDragOperation {
    NSDragOperation::Copy
}

/// Turns a point of AppKit, whose y grows upwards, into one of the board's window.
fn from_top_left(window: &NSWindow, point: NSPoint) -> (f32, f32) {
    let height = window
        .contentView()
        .map_or(0.0, |view| view.frame().size.height);
    (point.x as f32, (height - point.y) as f32)
}

extern "C-unwind" fn dragging_ended(_: &NSWindow, _: Sel, _: *mut AnyObject) {}

extern "C-unwind" fn perform_drop(window: &NSWindow, _: Sel, info: &AnyObject) -> Bool {
    // SAFETY: `info` conforms to NSDraggingInfo, which declares both methods.
    let (pasteboard, location): (Retained<NSPasteboard>, NSPoint) = unsafe {
        (
            msg_send![info, draggingPasteboard],
            msg_send![info, draggingLocation],
        )
    };
    let position = from_top_left(window, location);

    if file_paths(&pasteboard).is_empty() && receive_promises(&pasteboard, position) {
        return Bool::YES;
    }
    let contents = contents(&pasteboard, true);
    if contents.is_empty() {
        return Bool::NO;
    }
    send(Event::Drop(contents, position));
    Bool::YES
}

/// Where promised files arrive. One drop can deliver several files at different times, so
/// the folder is removed only when the app quits.
pub fn promises_folder() -> PathBuf {
    std::env::temp_dir().join(format!("whiteboard-{}", std::process::id()))
}

/// Browsers and Photos promise a file and write it only after the drop.
fn receive_promises(pasteboard: &NSPasteboard, position: (f32, f32)) -> bool {
    let classes = NSArray::from_slice(&[NSFilePromiseReceiver::class()]);
    // SAFETY: the class conforms to NSPasteboardReading.
    let receivers = unsafe { pasteboard.readObjectsForClasses_options(&classes, None) };
    let mut accepted = false;
    for (index, receiver) in receivers.iter().flatten().enumerate() {
        let Ok(receiver) = receiver.downcast::<NSFilePromiseReceiver>() else {
            continue;
        };
        let folder = promises_folder().join(format!("{}-{index}", unique()));
        if let Err(error) = fs::create_dir_all(&folder) {
            send(Event::Failed(format!("Cannot receive the file: {error}")));
            continue;
        }
        let destination = NSURL::fileURLWithPath(&NSString::from_str(&folder.to_string_lossy()));
        let reader = RcBlock::new(move |url: NonNull<NSURL>, error: *mut NSError| {
            // SAFETY: AppKit passes a valid URL, and an error or null.
            let (url, error) = unsafe { (url.as_ref(), error.as_ref()) };
            match (error, url.path()) {
                (None, Some(path)) => {
                    let path = PathBuf::from(path.to_string());
                    send(Event::Drop(vec![Content::Temporary(path)], position));
                }
                (Some(error), _) => {
                    send(Event::Failed(format!(
                        "Cannot receive the file: {}",
                        error.localizedDescription()
                    )));
                }
                (None, None) => send(Event::Failed("Cannot receive the file".into())),
            }
            send(Event::PromiseEnded);
        });
        // SAFETY: the options dictionary is empty and the block matches the signature.
        unsafe {
            receiver.receivePromisedFilesAtDestination_options_operationQueue_reader(
                &destination,
                &NSDictionary::new(),
                &NSOperationQueue::new(),
                &reader,
            );
        }
        // The names are known only after the call. The reader runs once for each.
        send(Event::PromisesStarted(receiver.fileNames().len().max(1)));
        accepted = true;
    }
    accepted
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn watch_double_tap() {
    let handler = RcBlock::new(|event: NonNull<NSEvent>| {
        // SAFETY: AppKit passes a valid event, on the main thread.
        let tapped = unsafe { event.as_ref() };
        if let Some(window) = MainThreadMarker::new().and_then(|mtm| tapped.window(mtm)) {
            send(Event::DoubleTap(from_top_left(
                &window,
                tapped.locationInWindow(),
            )));
        }
        event.as_ptr()
    });
    // SAFETY: the block returns the event it was given.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::SmartMagnify, &handler)
    };
    // The monitor lives as long as the app.
    std::mem::forget(monitor);
}

// MARK: Menu bar and Services

const OPACITIES: [u8; 5] = [30, 50, 75, 90, 100];

const TAG_PIN: isize = -1;
const TAG_FIT: isize = -2;
const TAG_ARRANGE: isize = -6;
const TAG_QUIT: isize = -3;
const TAG_CLIPBOARD: isize = -4;
const TAG_BLUR: isize = -5;

pub struct TargetIvars {
    item: Retained<NSStatusItem>,
    settings: Mutex<Settings>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `Target` does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WhiteboardTarget"]
    #[ivars = TargetIvars]
    pub struct Target;

    impl Target {
        #[unsafe(method(statusItemClicked:))]
        fn status_item_clicked(&self, _sender: Option<&AnyObject>) {
            let mtm = self.mtm();
            let menu_click = NSApplication::sharedApplication(mtm).currentEvent().is_some_and(|e| {
                e.r#type() == NSEventType::RightMouseUp
                    || e.modifierFlags().contains(NSEventModifierFlags::Control)
            });
            if !menu_click {
                return send(Event::ToggleWindow);
            }
            // The menu is attached only while open; otherwise it would open on left clicks.
            let item = &self.ivars().item;
            item.setMenu(Some(&self.menu()));
            if let Some(button) = item.button(mtm) {
                // SAFETY: performClick: accepts any sender.
                unsafe { button.performClick(None) };
            }
            item.setMenu(None);
        }

        #[unsafe(method(menuItemChosen:))]
        fn menu_item_chosen(&self, sender: &NSMenuItem) {
            send(match sender.tag() {
                TAG_PIN => Event::TogglePin,
                TAG_FIT => Event::FitAll,
                TAG_ARRANGE => Event::Arrange,
                TAG_QUIT => Event::Quit,
                TAG_CLIPBOARD => Event::SendClipboard,
                TAG_BLUR => Event::ToggleBlur,
                opacity => Event::SetOpacity(u8::try_from(opacity).unwrap_or(100)),
            });
        }

        #[unsafe(method(addToWhiteboard:userData:error:))]
        fn add_to_whiteboard(
            &self,
            pasteboard: &NSPasteboard,
            _user_data: Option<&NSString>,
            _error: *mut c_void,
        ) {
            send(Event::Send(contents(pasteboard, true)));
        }
    }
);

impl Target {
    fn menu(&self) -> Retained<NSMenu> {
        let mtm = self.mtm();
        let settings = *self.settings();
        let menu = NSMenu::new(mtm);
        let add = |menu: &NSMenu, title: &str, tag: isize, checked: bool| {
            let item = NSMenuItem::new(mtm);
            item.setTitle(&NSString::from_str(title));
            item.setTag(tag);
            // SAFETY: the target outlives the menu and implements the action.
            unsafe {
                item.setTarget(Some(self));
                item.setAction(Some(sel!(menuItemChosen:)));
            }
            if checked {
                item.setState(NSControlStateValueOn);
            }
            menu.addItem(&item);
        };
        add(&menu, "Add Clipboard (⌃⌘V)", TAG_CLIPBOARD, false);
        add(&menu, "Show All Objects", TAG_FIT, false);
        add(&menu, "Arrange Objects", TAG_ARRANGE, false);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add(&menu, "Always on Top", TAG_PIN, settings.pinned);
        let opacities = NSMenu::new(mtm);
        for opacity in OPACITIES {
            add(
                &opacities,
                &format!("{opacity}%"),
                opacity.into(),
                opacity == settings.opacity,
            );
        }
        let opacity_item = NSMenuItem::new(mtm);
        opacity_item.setTitle(&NSString::from_str("Background Opacity"));
        opacity_item.setSubmenu(Some(&opacities));
        menu.addItem(&opacity_item);
        add(&menu, "Blur Background", TAG_BLUR, settings.blur);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add(&menu, "Quit Whiteboard", TAG_QUIT, false);
        menu
    }

    fn settings(&self) -> std::sync::MutexGuard<'_, Settings> {
        self.ivars()
            .settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Keeps the check marks in the menu right.
    pub fn update_settings(&self, settings: Settings) {
        *self.settings() = settings;
    }
}

/// Adds the menu bar item and starts answering the "Add to Whiteboard" service.
pub fn install_target(settings: Settings) -> Result<Retained<Target>> {
    let mtm = MainThreadMarker::new().context("not on the main thread")?;
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    let target = Target::alloc(mtm).set_ivars(TargetIvars {
        item: item.clone(),
        settings: Mutex::new(settings),
    });
    // SAFETY: NSObject's init takes no arguments and returns the instance.
    let target: Retained<Target> = unsafe { msg_send![super(target), init] };
    if let Some(button) = item.button(mtm) {
        let name = NSString::from_str("Whiteboard");
        match NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("scribble.variable"),
            Some(&name),
        ) {
            Some(image) => button.setImage(Some(&image)),
            None => button.setTitle(&name),
        }
        // SAFETY: the caller keeps the target alive, and it implements the action.
        unsafe {
            button.setTarget(Some(&target));
            button.setAction(Some(sel!(statusItemClicked:)));
        }
        button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
    }
    // SAFETY: the target implements the message named in Info.plist.
    unsafe { NSApplication::sharedApplication(mtm).setServicesProvider(Some(&target)) };
    Ok(target)
}

// MARK: Thumbnails and dates

/// Writes a PNG preview of `source`, or its Finder icon when it has none.
pub async fn write_thumbnail(source: PathBuf, target: PathBuf, max: (f32, f32)) -> Result<()> {
    let (sender, receiver) = oneshot::channel::<Option<String>>();
    {
        let url =
            |path: &Path| NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let sender = Mutex::new(Some(sender));
        let done = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: Quick Look passes an error or null.
            let error = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
            if let Some(sender) = sender.lock().ok().and_then(|mut sender| sender.take()) {
                // The receiver is gone only when the app is quitting.
                let _ = sender.send(error);
            }
        });
        // SAFETY: plain values in, and the block only uses thread safe state.
        #[allow(
            deprecated,
            reason = "the replacement needs the same data plus a UTType"
        )]
        unsafe {
            let request =
                QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
                    QLThumbnailGenerationRequest::alloc(),
                    &url(&source),
                    NSSize::new(max.0.into(), max.1.into()),
                    2.0,
                    QLThumbnailGenerationRequestRepresentationTypes::All,
                );
            QLThumbnailGenerator::sharedGenerator()
                .saveBestRepresentationForRequest_toFileAtURL_withContentType_completionHandler(
                    &request,
                    &url(&target),
                    &NSString::from_str("public.png"),
                    &done,
                );
        }
    }
    match receiver.await {
        Ok(None) => Ok(()),
        Ok(Some(error)) => Err(anyhow!(error)),
        Err(_) => Err(anyhow!("Quick Look gave no answer")),
    }
}

pub fn format_date(seconds: u64) -> String {
    let date = NSDate::dateWithTimeIntervalSince1970(seconds as f64);
    NSDateFormatter::localizedStringFromDate_dateStyle_timeStyle(
        &date,
        NSDateFormatterStyle::MediumStyle,
        NSDateFormatterStyle::ShortStyle,
    )
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pasteboard(entries: &[(&str, &[u8])]) -> Vec<Content> {
        let pasteboard = NSPasteboard::pasteboardWithUniqueName();
        pasteboard.clearContents();
        for (kind, bytes) in entries {
            pasteboard.setData_forType(Some(&NSData::with_bytes(bytes)), &NSString::from_str(kind));
        }
        contents(&pasteboard, true)
    }

    #[test]
    fn pasteboard_precedence() {
        let image = || Content::Bytes {
            name: "Image.png".into(),
            bytes: b"png".to_vec(),
        };
        let text = |text: &str| Content::Text(RichText::plain(text));
        let (string, png) = ("public.utf8-plain-text", "public.png");
        type Case<'a> = (Vec<(&'a str, &'a [u8])>, Vec<Content>);
        let cases: Vec<Case> = vec![
            (vec![], vec![]),
            (vec![(string, b"  \n")], vec![]),
            (vec![(string, b"hello")], vec![text("hello")]),
            (vec![(png, b"png")], vec![image()]),
            (vec![(string, b"cells"), (png, b"png")], vec![text("cells")]),
            (
                vec![(string, b"https://a.b/c.png"), (png, b"png")],
                vec![image()],
            ),
            (
                vec![(string, b"https://a.b/c")],
                vec![text("https://a.b/c")],
            ),
            (
                vec![
                    ("public.file-url", b"file:///tmp/a%20b.txt"),
                    (string, b"a b.txt"),
                    (png, b"png"),
                ],
                vec![Content::Path("/tmp/a b.txt".into())],
            ),
        ];
        for (entries, expected) in cases {
            assert_eq!(pasteboard(&entries), expected);
        }
    }

    #[test]
    fn formatting_survives_the_pasteboard() {
        let html = "<p>Chữ <b>đậm</b> <a href='https://a.b/'>link</a> \
                    <span style='color:#ff0000;background:#ffff00'>màu</span></p>";
        let plain = "Chữ đậm link màu";
        let read = pasteboard(&[
            ("public.html", html.as_bytes()),
            ("public.utf8-plain-text", plain.as_bytes()),
        ]);
        let [Content::Text(text)] = read.as_slice() else {
            panic!("{read:?}");
        };
        assert_eq!(text.text, plain);
        let part = |part: &str| {
            let span = text.spans.iter().find(|s| &plain[s.start..s.end] == part);
            span.unwrap_or_else(|| panic!("no {part} in {text:?}"))
                .style
                .clone()
        };
        assert!(part("đậm").bold);
        assert_eq!(part("link").link.as_deref(), Some("https://a.b/"));
        assert_eq!(part("màu").background, Some(0xffff00));
        assert!(part("màu").color.is_some_and(|color| color >> 16 == 0xff));
        assert_eq!(text.spans.len(), 3);
    }
}
