//! The board document and the copied files, on disk.

use std::{
    collections::HashSet,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::{
    geometry::{Camera, Rect},
    groups,
    richtext::{RichText, Span},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Kind {
    Text {
        text: String,
        /// Formatting pasted with the text.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        spans: Vec<Span>,
    },
    File {
        /// Folder inside `files/` that holds the copy and its thumbnail.
        folder: String,
        name: String,
        /// Whether a thumbnail was generated.
        thumbnail: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    #[serde(flatten)]
    pub kind: Kind,
    pub rect: Rect,
    /// Seconds since the Unix epoch.
    pub added_at: u64,
    /// The size the user gave a text. It wraps at that width, and grows if it needs more height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<(f32, f32)>,
    /// Objects with the same number act as one object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u64>,
}

impl Item {
    /// The short format label shown on hover.
    pub fn format(&self) -> String {
        match &self.kind {
            Kind::Text { .. } => "Text".into(),
            Kind::File { name, .. } => Path::new(name)
                .extension()
                .map_or_else(|| "File".into(), |ext| ext.to_string_lossy().to_uppercase()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub pinned: bool,
    /// Background opacity in percent.
    pub opacity: u8,
    /// Blurs what is behind the window.
    pub blur: bool,
    pub window: Option<Rect>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            pinned: true,
            opacity: 75,
            blur: true,
            window: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Document {
    pub items: Vec<Item>,
    pub camera: Camera,
    pub settings: Settings,
}

impl Document {
    pub fn next_id(&self) -> u64 {
        self.items.iter().map(|item| item.id).max().unwrap_or(0) + 1
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(root.join("files"))
            .with_context(|| format!("cannot create {}", root.display()))?;
        Ok(Self { root })
    }

    fn document_path(&self) -> PathBuf {
        self.root.join("board.json")
    }

    pub fn folder(&self, folder: &str) -> PathBuf {
        self.root.join("files").join(folder)
    }

    pub fn file(&self, folder: &str, name: &str) -> PathBuf {
        self.folder(folder).join("content").join(name)
    }

    pub fn thumbnail(&self, folder: &str) -> PathBuf {
        self.folder(folder).join("thumbnail.png")
    }

    /// A sharper thumbnail, there only for objects that were enlarged.
    pub fn large_thumbnail(&self, folder: &str) -> PathBuf {
        self.folder(folder).join("large.png")
    }

    /// Loads the board. An unreadable one is set aside with its files, never overwritten.
    pub fn load(&self) -> Result<Document> {
        let path = self.document_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Document::default());
            }
            Err(error) => return Err(error).context("cannot read the board"),
        };
        match serde_json::from_slice::<Document>(&bytes) {
            Ok(mut document) => {
                // A text nobody typed in stays behind if the app stops during the edit.
                document.items.retain(
                    |item| !matches!(&item.kind, Kind::Text { text, .. } if text.trim().is_empty()),
                );
                for item in &mut document.items {
                    if let Kind::Text { text, spans } = &mut item.kind {
                        RichText::repair(text, spans);
                    }
                }
                groups::dissolve_small(&mut document.items);
                self.remove_unused_files(&document);
                Ok(document)
            }
            Err(error) => {
                let time = now();
                // The files go first: if this stops halfway, the next launch starts it over.
                // Left in place, they would look unused as soon as a new board is saved.
                let files = self.root.join("files");
                fs::rename(&files, self.root.join(format!("files.broken-{time}")))
                    .and_then(|()| fs::create_dir(&files))
                    .context("cannot set the files of the broken board aside")?;
                let backup = self.root.join(format!("board.broken-{time}.json"));
                fs::rename(&path, &backup).context("cannot set the broken board aside")?;
                eprintln!(
                    "whiteboard: {error}; the old board is kept at {}",
                    backup.display()
                );
                Ok(Document::default())
            }
        }
    }

    pub fn save(&self, document: &Document) -> Result<()> {
        let temporary = self.root.join("board.json.tmp");
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(document)?)?;
        // Without this, a power cut could leave the renamed file empty.
        file.sync_all()?;
        fs::rename(&temporary, self.document_path()).context("cannot save the board")
    }

    /// Deleted objects keep their files until the next launch, so undo can restore them.
    fn remove_unused_files(&self, document: &Document) {
        let used: HashSet<&str> = document
            .items
            .iter()
            .filter_map(|item| match &item.kind {
                Kind::File { folder, .. } => Some(folder.as_str()),
                Kind::Text { .. } => None,
            })
            .collect();
        let Ok(entries) = fs::read_dir(self.root.join("files")) else {
            return;
        };
        for entry in entries.flatten() {
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|name| used.contains(name))
                && let Err(error) = fs::remove_dir_all(entry.path())
            {
                eprintln!(
                    "whiteboard: cannot remove {}: {error}",
                    entry.path().display()
                );
            }
        }
    }

    fn new_folder(&self) -> Result<String> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        for attempt in 0..1000u32 {
            let folder = format!("{nanos:x}-{attempt}");
            match fs::create_dir(self.folder(&folder)) {
                Ok(()) => {
                    fs::create_dir(self.folder(&folder).join("content"))?;
                    return Ok(folder);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        anyhow::bail!("cannot create a folder for the file")
    }

    /// Copies a file or folder in. Returns its folder and name.
    pub fn import_path(&self, source: &Path) -> Result<(String, String)> {
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .with_context(|| format!("{} has no usable name", source.display()))?
            .to_owned();
        let canonical = source
            .canonicalize()
            .with_context(|| format!("cannot read {}", source.display()))?;
        // The copy goes into this folder, so copying it or a parent would never end.
        if self
            .root
            .join("files")
            .canonicalize()?
            .starts_with(canonical)
        {
            anyhow::bail!("cannot add {name}: it contains the board itself");
        }
        self.import(name, |target| copy(source, target))
            .with_context(|| format!("cannot copy {}", source.display()))
    }

    pub fn import_bytes(&self, name: &str, bytes: &[u8]) -> Result<(String, String)> {
        self.import(name.to_owned(), |target| fs::write(target, bytes))
    }

    fn import(
        &self,
        name: String,
        write: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<(String, String)> {
        let folder = self.new_folder()?;
        if let Err(error) = write(&self.file(&folder, &name)) {
            // Best effort: whatever stays behind is removed at the next launch.
            let _ = fs::remove_dir_all(self.folder(&folder));
            return Err(error.into());
        }
        Ok((folder, name))
    }
}

/// `fs::copy` clones on APFS, so copies on the same volume take no extra space.
fn copy(source: &Path, target: &Path) -> io::Result<()> {
    if fs::metadata(source)?.is_dir() {
        copy_dir(source, target)
    } else {
        fs::copy(source, target).map(drop)
    }
}

fn copy_dir(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let (kind, to) = (entry.file_type()?, target.join(entry.file_name()));
        if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(entry.path())?, to)?;
        } else if kind.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("board")).unwrap();
        (dir, store)
    }

    fn file_item(id: u64, folder: &str, name: &str) -> Item {
        Item {
            id,
            kind: Kind::File {
                folder: folder.into(),
                name: name.into(),
                thumbnail: false,
            },
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            added_at: 5,
            size: None,
            group: None,
        }
    }

    #[test]
    fn old_boards_still_load() {
        let (_dir, store) = store();
        let old = r#"{"items": [{"id": 1, "type": "text", "text": "a", "added_at": 1,
            "rect": {"x": 0, "y": 0, "w": 9, "h": 9}}]}"#;
        fs::write(store.document_path(), old).unwrap();
        let items = store.load().unwrap().items;
        assert_eq!((items[0].size, items[0].group), (None, None));
    }

    #[test]
    fn missing_board_is_empty() {
        let (_dir, store) = store();
        assert_eq!(store.load().unwrap(), Document::default());
    }

    #[test]
    fn save_and_load_round_trip() {
        let (_dir, store) = store();
        let mut document = Document::default();
        document.items.push(Item {
            id: 7,
            kind: Kind::Text {
                text: "xin chào 👋\n".into(),
                spans: vec![Span {
                    start: 0,
                    end: 1,
                    style: crate::richtext::Style {
                        bold: true,
                        color: Some(0xff0000),
                        ..Default::default()
                    },
                }],
            },
            rect: Rect::new(1.0, 2.0, 3.0, 4.0),
            added_at: 9,
            size: Some((3.0, 0.0)),
            group: None,
        });
        document.settings.opacity = 40;
        document.settings.blur = false;
        store.save(&document).unwrap();
        assert_eq!(store.load().unwrap(), document);
        assert_eq!(document.next_id(), 8);
    }

    #[test]
    fn broken_board_is_kept_aside_with_its_files() {
        let (_dir, store) = store();
        let (folder, name) = store.import_bytes("a.txt", b"a").unwrap();
        fs::write(store.document_path(), b"{ nope").unwrap();
        assert_eq!(store.load().unwrap(), Document::default());
        // The launch after that one must not clean the files up either.
        store.save(&Document::default()).unwrap();
        store.load().unwrap();
        let kept = |prefix: &str| {
            fs::read_dir(&store.root)
                .unwrap()
                .flatten()
                .find(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
                .unwrap()
                .path()
        };
        assert_eq!(fs::read(kept("board.broken-")).unwrap(), b"{ nope");
        let file = kept("files.broken-")
            .join(folder)
            .join("content")
            .join(name);
        assert_eq!(fs::read(file).unwrap(), b"a");
    }

    #[test]
    fn load_drops_blank_texts() {
        let (_dir, store) = store();
        let text = |id, text: &str| Item {
            id,
            kind: Kind::Text {
                text: text.into(),
                spans: Vec::new(),
            },
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            added_at: 5,
            size: None,
            group: None,
        };
        let items = vec![text(1, ""), text(2, " \n"), text(3, "a")];
        store
            .save(&Document {
                items,
                ..Document::default()
            })
            .unwrap();
        assert_eq!(store.load().unwrap().items, [text(3, "a")]);
    }

    #[test]
    fn folder_with_the_board_is_refused() {
        let (dir, store) = store();
        for source in [dir.path(), &store.root, &store.root.join("files")] {
            let error = store.import_path(source).unwrap_err();
            assert!(
                error.to_string().contains("contains the board"),
                "{error:#}"
            );
        }
        assert_eq!(fs::read_dir(store.root.join("files")).unwrap().count(), 0);
    }

    #[test]
    fn import_survives_removal_of_the_original() {
        let (dir, store) = store();
        let source = dir.path().join("ảnh.png");
        fs::write(&source, b"data").unwrap();
        let (folder, name) = store.import_path(&source).unwrap();
        fs::remove_file(&source).unwrap();
        assert_eq!(fs::read(store.file(&folder, &name)).unwrap(), b"data");
        assert_eq!(file_item(1, &folder, &name).format(), "PNG");
    }

    #[test]
    fn import_copies_folders_and_keeps_links() {
        let (dir, store) = store();
        let source = dir.path().join("folder");
        fs::create_dir_all(source.join("inner")).unwrap();
        fs::write(source.join("inner/a.txt"), b"a").unwrap();
        std::os::unix::fs::symlink("inner/a.txt", source.join("link")).unwrap();
        let (folder, name) = store.import_path(&source).unwrap();
        let copy = store.file(&folder, &name);
        assert_eq!(fs::read(copy.join("inner/a.txt")).unwrap(), b"a");
        assert_eq!(
            fs::read_link(copy.join("link")).unwrap(),
            Path::new("inner/a.txt")
        );
    }

    #[test]
    fn failed_import_leaves_nothing_behind() {
        let (dir, store) = store();
        assert!(store.import_path(&dir.path().join("missing.mov")).is_err());
        assert_eq!(fs::read_dir(store.root.join("files")).unwrap().count(), 0);
    }

    #[test]
    fn load_removes_only_unused_files() {
        let (_dir, store) = store();
        let (used, used_name) = store.import_bytes("a", b"a").unwrap();
        let (unused, _) = store.import_bytes("b", b"b").unwrap();
        let document = Document {
            items: vec![file_item(1, &used, &used_name)],
            ..Document::default()
        };
        store.save(&document).unwrap();
        store.load().unwrap();
        assert!(store.folder(&used).exists());
        assert!(!store.folder(&unused).exists());
    }
}
