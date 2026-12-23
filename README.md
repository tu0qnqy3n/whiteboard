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

### Mouse and trackpad

| Gesture | Action |
| --- | --- |
| Drag an object | Move it, or the whole group if it is one of several selected objects |
| Drag from an empty spot | Select the objects the rectangle touches |
| Double-click an empty spot | Write a new text |
| Double-click an object | Edit a text, or preview a file |
| Right-click | Open the menu for the object or the board |
| Two-finger scroll | Move around the board |
| Pinch, or `⌘` and scroll | Zoom |
| Two-finger double tap | Arrange all objects to fit (needs **System Settings → Trackpad → Smart zoom**) |
