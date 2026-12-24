<p align="center">
  <img src="assets/logo.svg" width="128" height="128" alt="Whiteboard logo">
</p>

# Whiteboard

A small always-on-top macOS board where you can drop text, images, videos and files, so you can keep them at hand without switching apps.

## Install

Requires macOS 13 or later, [Rust](https://rustup.rs) and the Xcode Command Line Tools (`xcode-select --install`).

From the root of this repository:

```sh
sh bundle/build.sh
ditto dist/Whiteboard.app /Applications/Whiteboard.app
rm -r dist
open /Applications/Whiteboard.app
```

To add things from the right-click menu of other apps, use **Services → Add to Whiteboard**. If it is missing, turn it on in **System Settings → Keyboard → Keyboard Shortcuts → Services**.

## Shortcuts

### Anywhere in macOS

| Shortcut | Action |
| --- | --- |
| `⌃⌘V` | Add the clipboard to the board |

### On the board

| Shortcut | Action |
| --- | --- |
| `⌘V` | Paste, keeping text formatting |
| `⇧⌘V` | Paste text without formatting |
| `⌘C` / `⌘X` | Copy / cut the selected object |
| `⌘A` | Select all objects |
| `⌫` | Delete the selected objects |
| `⌘Z` / `⇧⌘Z` | Undo / redo |
| `⌘G` / `⇧⌘G` | Group / ungroup the selected objects |
| `⇧⌘A` | Arrange all objects to fit |
| `⌘0` | Show all objects |
| `⌘+` / `⌘-` | Zoom in / out |
| Any text | Write a new text, or add to the selected one |
| `Return` | Edit the selected text, or preview the selected file |
| `Space` | Preview the selected file |
| `Esc` | Clear the selection, or hide the window if nothing is selected |
| `⌘W` | Hide the window |
| `⌘Q` | Quit |

### While editing text

| Shortcut | Action |
| --- | --- |
| `⌘Return` | Finish and keep the text selected |
| `Esc` | Finish and clear the selection |

Markdown is formatted as soon as you type its closing marker. `⌘Z` brings the markers back.

| Markdown | Result |
| --- | --- |
| `**text**` | Bold |
| `__text__` | Italic |
| `~~text~~` | Strikethrough |
| `` `text` `` | Code |
| ```` ```text``` ```` | Code, over several lines |
| `[text](address)` | Link |

Start a line with `- ` or `* ` for a bullet list, or `1. ` for a numbered one. `Return` adds the next item, and `Return` on an empty item ends the list.

To change the style, list or capitals of a part of the text, highlight it, then right-click or force click it.

### Mouse and trackpad

| Gesture | Action |
| --- | --- |
| Drag an object | Move it, with its group and any other selected objects |
| Drag a side or corner of the selected object | Resize it. Text wraps to the new width |
| Double-click a side or corner of a text | Let it have the size it needs again |
| Click or drag on the minimap | Go to that part of the board |
| `⇧`-click or `⌘`-click an object | Add it to the selected objects, or take it out |
| Drag from an empty spot | Select the objects the rectangle touches. Hold `⇧` or `⌘` to keep those already selected |
| Double-click an empty spot | Write a new text |
| Double-click an object | Edit a text, or preview a file, also inside a group |
| `⌘`-click a link | Open it |
| Right-click | Open the menu for the highlighted text, the object or the board |
| Two-finger scroll | Move around the board |
| Pinch, or `⌘` and scroll | Zoom |
| Two-finger double tap | Zoom in on the object under the pointer, or show all objects if it is already enlarged (needs **System Settings → Trackpad → Smart zoom**) |
