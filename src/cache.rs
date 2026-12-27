//! Keeps what the last scan of a folder found, so the next start has something to show at once.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::{env, fs, process, str};

use crate::git::Change;
use crate::scan::{Found, Part, Source};

/// The first field of a file. It changes with the format, so that no older file is read.
const VERSION: &str = "rex-file-viewer 1";
const EXTENSION: &str = "scan";
/// Fields are separated by the one character that a path can't have.
const END: char = '\0';

const CHANGES: [(&str, Option<Change>); 6] = [
    ("-", None),
    ("A", Some(Change::Added)),
    ("M", Some(Change::Modified)),
    ("D", Some(Change::Deleted)),
    ("R", Some(Change::Renamed)),
    ("U", Some(Change::Untracked)),
];

pub struct Cache {
    folder: PathBuf,
}

impl Cache {
    /// In the user's cache folder. There is none without a home folder.
    pub fn of_user() -> Option<Self> {
        let folder = |name| env::var_os(name).filter(|value| !value.is_empty());
        let caches = folder("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(folder("HOME")?).join(".cache")))?;
        Some(Self::in_folder(caches.join("rex-file-viewer")))
    }

    pub fn in_folder(folder: PathBuf) -> Self {
        Self { folder }
    }

    fn file_of(&self, root: &Path) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        root.hash(&mut hasher);
        let name = format!("{:016x}.{EXTENSION}", hasher.finish());
        self.folder.join(name)
    }

    /// What was found the last time, or nothing.
    pub fn read(&self, root: &Path) -> Vec<Part> {
        let saved = fs::read_to_string(self.file_of(root)).unwrap_or_default();
        decode(root, &saved).unwrap_or_default()
    }

    pub fn write<'a>(&self, root: &Path, parts: impl Iterator<Item = &'a Part>) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.folder)?;
        let file = self.file_of(root);
        // Another window may be reading or writing it.
        let next = file.with_extension(format!("{}.{EXTENSION}", process::id()));
        let mut options = fs::OpenOptions::new();
        let options = options.write(true).create(true).truncate(true).mode(0o600);
        options
            .open(&next)?
            .write_all(encode(root, parts).as_bytes())?;
        fs::rename(next, file)?;
        self.clean()
    }

    pub fn delete(&self) -> io::Result<()> {
        match fs::remove_dir_all(&self.folder) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Deletes what was kept for folders that are gone, and what is left of windows that were
    /// closed while they wrote.
    fn clean(&self) -> io::Result<()> {
        for entry in fs::read_dir(&self.folder)?.flatten() {
            let path = entry.path();
            let is_ours = path.extension().is_some_and(|name| name == EXTENSION);
            let is_used = |root: PathBuf| root.exists() && self.file_of(&root) == path;
            if is_ours && !root_of(&path).is_some_and(is_used) {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

/// The folder that a file in the cache is about, or `None` if this version can't read it.
fn root_of(file: &Path) -> Option<PathBuf> {
    let mut start = Vec::new();
    // Longer than any path.
    let mut file = fs::File::open(file).ok()?.take(8192);
    file.read_to_end(&mut start).ok()?;
    let mut fields = start.split(|&byte| byte == END as u8);
    let version = fields.next()?;
    let root = str::from_utf8(fields.next()?).ok()?;
    (version == VERSION.as_bytes()).then(|| PathBuf::from(root))
}

fn encode<'a>(root: &Path, parts: impl Iterator<Item = &'a Part>) -> String {
    let mut text = format!("{VERSION}{END}{}{END}", root.display());
    for part in parts {
        let (kind, path) = match &part.source {
            Source::Repository(path) => ("repository", path),
            Source::Folder(path) => ("folder", path),
        };
        let count = part.files.len().to_string();
        let mut fields = vec![kind, path, &part.since, &count];
        let times: Vec<_> = part.files.iter().map(|file| file.at.to_string()).collect();
        for (file, at) in part.files.iter().zip(&times) {
            let change = CHANGES.iter().find(|(_, change)| *change == file.change);
            fields.extend([
                change.map_or("-", |(name, _)| name),
                at,
                &file.path,
                &file.from,
            ]);
        }
        for field in fields {
            text.push_str(field);
            text.push(END);
        }
    }
    text
}

fn decode(root: &Path, text: &str) -> Option<Vec<Part>> {
    // Without the last one, the file isn't whole.
    let mut fields = text.strip_suffix(END)?.split(END);
    if fields.next()? != VERSION || Path::new(fields.next()?) != root {
        return None;
    }
    let mut parts = Vec::new();
    while let Some(kind) = fields.next() {
        let path = fields.next()?.to_owned();
        let source = match kind {
            "repository" => Source::Repository(path),
            "folder" => Source::Folder(path),
            _ => return None,
        };
        let since = fields.next()?.to_owned();
        let count = fields.next()?.parse().ok()?;
        let mut files = Vec::new();
        for _ in 0..count {
            let name = fields.next()?;
            let (_, change) = CHANGES.iter().find(|(change, _)| *change == name)?;
            files.push(Found {
                change: *change,
                at: fields.next()?.parse().ok()?,
                path: fields.next()?.to_owned(),
                from: fields.next()?.to_owned(),
            });
        }
        parts.push(Part {
            source,
            since,
            files,
        });
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(source: Source, files: &[(&str, Option<Change>)]) -> Part {
        let found = |&(path, change): &(&str, _)| Found {
            path: path.to_owned(),
            at: 1_700_000_000_123,
            change,
            from: "old\nname".to_owned(),
        };
        Part {
            source,
            since: "abc".to_owned(),
            files: files.iter().map(found).collect(),
        }
    }

    #[test]
    fn a_scan_is_read_back_as_it_was() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("프로젝트");
        fs::create_dir(&root).unwrap();
        let cache = Cache::in_folder(folder.path().join("cache"));
        assert_eq!(cache.read(&root), []);
        let parts = [
            part(Source::Folder(String::new()), &[("a b\t.md", None)]),
            part(
                Source::Repository("app/".to_owned()),
                &[
                    ("app/x", Some(Change::Renamed)),
                    ("app/y", Some(Change::Untracked)),
                ],
            ),
            part(Source::Repository("empty/".to_owned()), &[]),
        ];
        cache.write(&root, parts.iter()).unwrap();
        assert_eq!(cache.read(&root), parts);
        assert_eq!(cache.read(folder.path()), [], "another folder has its own");
    }

    #[test]
    fn a_damaged_or_older_file_counts_as_none() {
        let root = Path::new("/x");
        let parts = [part(
            Source::Folder(String::new()),
            &[("a", None), ("b", None)],
        )];
        let text = encode(root, parts.iter());
        assert_eq!(decode(root, &text).unwrap(), parts);
        assert_eq!(decode(root, &text[..text.len() - 8]), None);
        assert_eq!(
            decode(
                root,
                &text.replacen("rex-file-viewer 1", "rex-file-viewer 0", 1)
            ),
            None
        );
        assert_eq!(decode(root, ""), None);
    }

    #[test]
    fn what_nobody_reads_anymore_is_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let cache = Cache::in_folder(folder.path().join("cache"));
        let (gone, stays) = (folder.path().join("gone"), folder.path().join("stays"));
        fs::create_dir(&gone).unwrap();
        fs::create_dir(&stays).unwrap();
        cache.write(&gone, [].iter()).unwrap();
        fs::write(cache.folder.join("notes.txt"), "not ours").unwrap();
        fs::remove_dir(&gone).unwrap();
        let left = cache.folder.join("0.1.scan");
        fs::write(&left, encode(&stays, [].iter())).unwrap();
        cache.write(&stays, [].iter()).unwrap();
        assert!(!cache.file_of(&gone).exists());
        assert!(!left.exists());
        assert!(cache.file_of(&stays).exists());
        assert!(cache.folder.join("notes.txt").exists());
    }
}
